# Conventions

How we write documentation, comments, imports and return values in this project. The goal: a developer who is new to this codebase, and maybe new to Rust, understands the code from reading it.

## Doc comments (`///` and `//!`)

Doc comments become the documentation on docs.rs. Write them as one developer explaining the code to another.

### The first sentence

Say what the item does or what it is, in one plain sentence.

- **Functions** start with a verb: "Sends", "Returns", "Creates", "Waits".
- **Types** say what a value represents: "Settings for the Flare client.", "One log line, or an event such as an exception."
- **Modules** (`//!`) say what the module is responsible for and how it fits in the rest of the crate.

### After the first sentence

Add what a reader needs to use the item correctly:

- **When** to use it, and what it returns.
- **Edge cases**: what happens when the Flare client is disabled, the queue is full, or a timeout passes.
- **Defaults and units**: "The default is 10 seconds.", "in nanoseconds since the Unix epoch".
- **Why**, when a choice is not obvious: a Flare requirement, an OTLP rule, a performance reason.

Explain what is specific to this code. Common Rust patterns, like `Mutex<Option<T>>`, `Arc`, or builder methods, need no explanation.

### Style

- Write full sentences with a subject and a verb.
- Name the thing you talk about. Write "the worker thread", not "it" or "the one that `init` starts".
- Use one idea per sentence, and common words.
- Explain a term the first time a file uses it, or link to the item that explains it: [`Config`], [`Transport`].
- Put code, field names and values in backticks: `service.name`, `None`, `/v1/logs`.
- Do not use contractions. Write "does not", not "doesn't", and "cannot", not "can't".

### Sections

- `# Examples` on public items whose use is not obvious. Examples are compiled as tests, so keep them correct.
- `# Errors` on every public function that returns a `Result`: when does it fail?
- `# Panics` on every public function that can panic. Our lints make library code panic-free, so this should be rare.

### Private items

Give private items (`pub(crate)` and below) a doc comment when the name alone does not explain the purpose. Use the same style.

### Example

Instead of:

```rust
/// The client that [`init`] installs. Every free function uses it.
static CLIENT: RwLock<Option<Arc<Client>>> = RwLock::new(None);
```

write:

```rust
/// The global Flare client.
///
/// [`init`] stores the client here, and public functions like [`flush`] read it
/// from here. It is `None` before `init` runs, after the [`Guard`] is dropped,
/// and when the Flare client is disabled.
static CLIENT: RwLock<Option<Arc<Client>>> = RwLock::new(None);
```

## Code comments (`//`)

- Explain **why** the code does something, when the code cannot say it: a workaround, a Flare quirk, a rule from a spec.
- Keep them short: one or two lines.
- Add one only when it gives the reader something the code does not. Clear code needs no comment.
- Do not use contractions, the same as in doc comments.

## Imports (`use`)

Put imports in four groups, with a blank line between groups:

1. `std`, `core` and `alloc`.
2. External crates, like `serde` or `tracing`.
3. Crates from this workspace, like `flareapp_core`.
4. This crate: `super::`, `self::` and `crate::`.

```rust
use std::sync::Arc;

use serde_json::Value;

use flareapp_otlp::KeyValue;

use super::Report;
use crate::config::Config;
```

`cargo fmt` sorts the imports inside each group, but it does not make the groups on stable Rust. Check them yourself.

## Return values

Put a blank line before the return value at the end of a function, a closure or an async block: its last expression, without `return`. This applies to each function, closure and async block that returns a value and has more than one statement, also a short one:

```rust
pub fn api_key<S: Into<String>>(mut self, api_key: S) -> Self {
    self.api_key = Some(api_key.into().trim().to_owned());

    self
}

let names = users.iter().map(|user| {
    let name = user.name.trim();

    name.to_lowercase()
});
```

A function, closure or async block that returns nothing needs no blank line, also when it ends with an `if` block. `cargo fmt` and clippy do not check this rule, so check it yourself.

## Words we use

Use these words for these things, everywhere: in code, docs and comments.

| Word | Meaning |
|---|---|
| **Flare** | The service that receives the errors, logs and traces, and shows them. |
| **Flare client** | This library: the code that collects the data in an app and sends it to Flare. |
| **OTLP** | The OpenTelemetry protocol: the standard format for logs and traces. |
| **trace** | Everything that happened for one request or job, as a tree of spans. |
| **span** | One timed operation in a trace, like a database query. |
| **log record** | One log line, or an event such as an exception. |
| **attribute** | A named value, like `http.route` = `/users/{id}`. |
| **resource** | The attributes that describe who sends the data: service, process, machine. |
| **signal** | A kind of data: errors, logs or traces. Each has its own endpoint. |
| **batch** | A group of log records or spans sent in one request. |
| **worker thread** | The background thread that batches and sends data. |
| **transport** | The HTTP client that sends one request. |
| **flush** | Send everything that is waiting, now. |
