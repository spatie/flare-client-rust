//! Defines the `#[flareapp::main]` attribute. Use the attribute through the
//! `flareapp` crate, which re-exports it.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{ToTokens, quote, quote_spanned};
use syn::meta::ParseNestedMeta;
use syn::parse::Parser;
use syn::{Block, ItemFn, Lit, LitBool, LitStr, Path, ReturnType, Signature, Type};

/// The arguments the attribute accepts, for error messages.
const ARGUMENTS: &str = "environment, traces_sample_rate, debug, config, crate";

/// Starts the Flare client at the start of `main`, and keeps the client running
/// until `main` ends.
///
/// - The configuration comes from the environment variables or the `.env` file
///   (see `flareapp::Config::new`), the name and version of your crate, and these
///   arguments, each at most once:
///   - `environment = "production"`
///   - `traces_sample_rate = 0.1`
///   - `debug = true`
///   - `config = my_config`: a function `fn my_config() -> flareapp::Config` that
///     returns the starting configuration. Use a function for settings that need
///     code. Start the function body with `flareapp::config!()`.
///   - `crate = "path"`: the path to the `flareapp` crate, when you renamed it.
/// - If `main` returns an `Err`, the macro reports the error before the program
///   exits. The error is still returned, so Rust still prints the error.
///   - The macro reports the error when the return type is named `Result`, like
///     `Result<(), E>`, `io::Result<()>` or `anyhow::Result<()>`.
///   - The macro does not see through an alias with another name, like
///     `type AppResult = Result<(), E>`. With `fn main() -> AppResult`, an `Err`
///     is not reported.
/// - The attribute works on `async fn main` together with `#[tokio::main]`, in
///   either order.
///
/// # Examples
///
/// ```no_run
/// # fn run_app() -> Result<(), Box<dyn std::error::Error>> { Ok(()) }
/// #[flareapp::main]
/// fn main() -> Result<(), Box<dyn std::error::Error>> {
///     run_app()?;
///     Ok(())
/// }
/// ```
#[proc_macro_attribute]
pub fn main(arguments: TokenStream, item: TokenStream) -> TokenStream {
    let original = TokenStream2::from(item.clone());
    let mut options = Options::default();
    let parser = syn::meta::parser(|meta| options.parse(&meta));

    let expanded = parser
        .parse(arguments)
        .and_then(|()| syn::parse::<ItemFn>(item))
        .and_then(|function| expand(&options, function));

    match expanded {
        Ok(tokens) => tokens.into(),
        // Keep the function, so that the compiler shows only the error of this
        // macro, and no second error about a missing `main`.
        Err(error) => {
            let mut tokens = error.into_compile_error();
            tokens.extend(original);
            tokens.into()
        }
    }
}

/// The parsed attribute arguments.
#[derive(Default)]
struct Options {
    environment: Option<LitStr>,
    traces_sample_rate: Option<f64>,
    debug: Option<LitBool>,
    config: Option<Path>,
    krate: Option<Path>,
}

impl Options {
    fn parse(&mut self, meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
        if meta.path.is_ident("environment") {
            set_once(&mut self.environment, meta.value()?.parse()?, meta)?;
        } else if meta.path.is_ident("traces_sample_rate") {
            set_once(&mut self.traces_sample_rate, parse_rate(meta)?, meta)?;
        } else if meta.path.is_ident("debug") {
            set_once(&mut self.debug, parse_bool(meta)?, meta)?;
        } else if meta.path.is_ident("config") {
            set_once(&mut self.config, meta.value()?.parse()?, meta)?;
        } else if meta.path.is_ident("crate") {
            let path: LitStr = meta.value()?.parse()?;
            set_once(&mut self.krate, path.parse()?, meta)?;
        } else {
            let name = meta.path.to_token_stream().to_string();
            return Err(meta.error(format!(
                "unknown argument `{name}`, expected one of: {ARGUMENTS}"
            )));
        }

        Ok(())
    }
}

/// Stores `value` in `slot`. Fails when the attribute sets the same argument
/// twice. Without this check, the last value wins without a warning.
fn set_once<T>(slot: &mut Option<T>, value: T, meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
    if slot.is_some() {
        let name = meta.path.to_token_stream().to_string();
        return Err(syn::Error::new_spanned(
            &meta.path,
            format!("the argument `{name}` is set more than once"),
        ));
    }
    *slot = Some(value);

    Ok(())
}

/// Reads a sample rate like `0.1` or `1`, between 0 and 1.
fn parse_rate(meta: &ParseNestedMeta<'_>) -> syn::Result<f64> {
    let literal: Lit = meta.value()?.parse()?;
    let rate = match &literal {
        Lit::Float(rate) => rate.base10_parse::<f64>()?,
        Lit::Int(rate) => rate.base10_parse::<f64>()?,
        _ => {
            return Err(syn::Error::new_spanned(
                literal,
                "expected a number like `0.1`",
            ));
        }
    };

    if (0.0..=1.0).contains(&rate) {
        Ok(rate)
    } else {
        Err(syn::Error::new_spanned(
            literal,
            "the sample rate must be between 0.0 and 1.0",
        ))
    }
}

/// Reads `true` or `false`.
fn parse_bool(meta: &ParseNestedMeta<'_>) -> syn::Result<LitBool> {
    meta.value()?
        .parse()
        .map_err(|error| syn::Error::new(error.span(), "expected `true` or `false`"))
}

/// Returns the new `main` function, with the body from [`wrap_body`]. Fails when
/// the function has arguments.
fn expand(options: &Options, function: ItemFn) -> syn::Result<TokenStream2> {
    if !function.sig.inputs.is_empty() {
        return Err(syn::Error::new_spanned(
            &function.sig.inputs,
            "`#[flareapp::main]` only works on functions without arguments, like `main`",
        ));
    }

    let krate = options
        .krate
        .clone()
        .unwrap_or_else(|| syn::parse_quote!(::flareapp));
    let config = config_expression(options, &krate);

    // `modifiers` only holds the unstable `default` keyword, which `main` cannot use.
    let ItemFn {
        attrs,
        vis,
        sig,
        block,
        ..
    } = function;
    let body = wrap_body(&sig, &block, &krate, &config);

    Ok(quote! {
        #(#attrs)*
        #vis #sig #body
    })
}

/// Returns the body of the new `main` function. The body starts the Flare client
/// and runs the original body. When the function returns a `Result`, the body also
/// reports an `Err`.
fn wrap_body(sig: &Signature, block: &Block, krate: &Path, config: &TokenStream2) -> TokenStream2 {
    // With `Span::mixed_site()`, local names in the generated code, like `result`,
    // cannot clash with names in the app. Lints also treat that code as generated
    // and skip it.
    let span = Span::mixed_site();

    // Keep the body unchanged when the function has no return type, or when the
    // return type cannot hold an `Err`. Rust does not allow types like
    // `impl Termination` and `!` in a closure or in a `let`.
    let result_type = match &sig.output {
        ReturnType::Type(_, return_type) if returns_result(return_type) => Some(return_type),
        _ => None,
    };
    let Some(return_type) = result_type else {
        return quote_spanned! {span=>
            {
                let _flare = #krate::init(#config);
                #block
            }
        };
    };

    // The body moves into a closure, so `return` and `?` still work, and the code
    // can check the result. Lints like `clippy::unnecessary_wraps` check an inner
    // function as app code, but not a closure.
    let call = if sig.asyncness.is_some() {
        quote_spanned!(span=> (async move || -> #return_type #block)().await)
    } else {
        quote_spanned!(span=> (move || -> #return_type #block)())
    };
    let report = quote_spanned! {span=>
        if let ::core::result::Result::Err(error) = &result {
            #krate::__report_main_error!(error);
        }
    };

    quote_spanned! {span=>
        {
            let _flare = #krate::init(#config);
            let result: #return_type = #call;
            #report
            result
        }
    }
}

/// Returns the expression that builds the configuration: the `config` function
/// or `config!()`, with the attribute arguments on top.
fn config_expression(options: &Options, krate: &Path) -> TokenStream2 {
    let mut config = options
        .config
        .as_ref()
        .map_or_else(|| quote!(#krate::config!()), |function| quote!(#function()));

    if let Some(environment) = &options.environment {
        config = quote!(#config.environment(#environment));
    }
    if let Some(rate) = options.traces_sample_rate {
        config = quote!(#config.traces_sample_rate(#rate));
    }
    if let Some(debug) = &options.debug {
        config = quote!(#config.debug(#debug));
    }

    config
}

/// Returns `true` when the last name of the return type is `Result`, like in
/// `anyhow::Result<()>` or `io::Result<()>`. A macro sees only the names of types,
/// so an alias with another name returns `false`.
fn returns_result(return_type: &Type) -> bool {
    match return_type {
        Type::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "Result"),
        _ => false,
    }
}
