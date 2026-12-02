//! The `Flare` config section, which a Laravel app reads from its environment and
//! can change in a config file.

use std::fmt;

use laravel::config::Section;
use tracing::Level;

use flareapp_core::Config;

/// The settings of Flare in a Laravel app.
///
/// Laravel reads the section from its environment, so `.env` and the variables
/// of the process apply. A setting that the section leaves
/// empty keeps the value of the config that the app passed to the provider, like
/// the value of `flareapp::config!()`. A setting that the section sets wins.
///
/// To change a setting in code, change the section in a `with_config` callback.
/// The callbacks run after Laravel reads the section from the environment. A
/// config file with `#[config::section]` only replaces the sections of Laravel
/// itself.
///
/// ```no_run
/// use flareapp_laravel::Flare;
///
/// laravel::Application::configure().with_config(|config, _| {
///     let flare = config.section_mut::<Flare>();
///     flare.traces_sample_rate = Some(0.1);
///     flare.send_logs = Some(tracing::Level::WARN);
/// });
/// ```
///
/// To keep the database queries out of the reports, set
/// `FLARE_REPORT_QUERIES=false`, or set `report_queries` to `false` in the
/// callback.
///
/// When a variable has a value that does not parse, like `FLARE_DEBUG=maybe`,
/// Laravel refuses to start, and lists the variable with every other problem.
/// The `Debug` output hides the API key, while keeping the other settings visible.
#[derive(Clone, Section)]
pub struct Flare {
    /// The private API key of the Flare project. Without a key, Flare is disabled.
    #[env("FLARE_KEY")]
    pub key: Option<String>,
    /// The environment that Flare shows, like `production`. Without an
    /// environment, Flare sends the environment of Laravel, `APP_ENV`.
    #[env("FLARE_ENVIRONMENT")]
    pub environment: Option<String>,
    /// The share of traces to send, from `0.0` (none) to `1.0` (all).
    #[env("FLARE_TRACES_SAMPLE_RATE")]
    pub traces_sample_rate: Option<f64>,
    /// The URL that Flare sends its data to.
    #[env("FLARE_ENDPOINT")]
    pub endpoint: Option<String>,
    /// Prints what the Flare client does to stderr.
    #[env("FLARE_DEBUG")]
    pub debug: Option<bool>,
    /// The minimum level of the events that go to Flare as logs, like `info`.
    /// Flare sends the events at this level and above. The variable takes the names
    /// of the `tracing` levels: `error`, `warn`, `info`, `debug` and `trace`. Off by
    /// default, because logs use your Flare log quota.
    #[env("FLARE_SEND_LOGS")]
    pub send_logs: Option<Level>,
    /// Adds the database queries of a request, a command or a job to the error
    /// reports of that piece of work. On by default. A query goes to Flare
    /// without its bound values, and with every literal of the SQL replaced by
    /// `?`. The setting needs the feature of the database driver, like
    /// `database-postgres` of this crate or `laravel-postgres` of `flareapp`.
    #[env("FLARE_REPORT_QUERIES", default = true)]
    pub report_queries: bool,
}

impl fmt::Debug for Flare {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Flare")
            .field("key", &self.key.as_ref().map(|_| "<hidden>"))
            .field("environment", &self.environment)
            .field("traces_sample_rate", &self.traces_sample_rate)
            .field("endpoint", &self.endpoint)
            .field("debug", &self.debug)
            .field("send_logs", &self.send_logs)
            .field("report_queries", &self.report_queries)
            .finish()
    }
}

impl Flare {
    /// Puts the settings that the section sets in `config`. A setting that the
    /// section leaves empty, or sets to a blank text, keeps the value of `config`.
    ///
    /// Without an environment in the section or in `config`, the config gets
    /// `app_environment`, the environment of Laravel.
    pub(crate) fn apply(&self, config: Config, app_environment: &str) -> Config {
        let mut config = config;
        if let Some(key) = non_blank(self.key.as_deref()) {
            config = config.api_key(key);
        }
        if let Some(endpoint) = non_blank(self.endpoint.as_deref()) {
            config = config.endpoint(endpoint);
        }
        if let Some(environment) = non_blank(self.environment.as_deref()) {
            config = config.environment(environment);
        }
        if let Some(rate) = self.traces_sample_rate {
            config = config.traces_sample_rate(rate);
        }
        if let Some(debug) = self.debug {
            config = config.debug(debug);
        }

        config.default_environment(app_environment)
    }
}

/// Returns the text without the spaces around the text, or `None` for a missing
/// or blank text.
pub(crate) fn non_blank(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the `Debug` text of the config, which shows each setting, with the
    /// API key hidden.
    fn settings(section: &Flare, config: Config) -> String {
        format!("{:?}", section.apply(config, "staging"))
    }

    #[test]
    fn a_setting_of_the_section_wins_over_the_config() {
        let section = Flare {
            environment: Some("qa".to_owned()),
            ..Flare::default()
        };

        let settings = settings(&section, Config::new().environment("production"));

        assert!(
            settings.contains(r#"environment: Some("qa")"#),
            "{settings}"
        );
    }

    #[test]
    fn an_empty_section_keeps_the_settings_of_the_config() {
        let settings = settings(&Flare::default(), Config::new().environment("production"));

        assert!(
            settings.contains(r#"environment: Some("production")"#),
            "{settings}"
        );
    }

    #[test]
    fn without_an_environment_the_config_gets_the_environment_of_laravel() {
        let settings = settings(&Flare::default(), Config::new());

        assert!(
            settings.contains(r#"environment: Some("staging")"#),
            "{settings}"
        );
    }

    #[test]
    fn a_blank_key_keeps_the_config_without_a_key() {
        let section = Flare {
            key: Some("  ".to_owned()),
            ..Flare::default()
        };

        let settings = settings(&section, Config::new());

        assert!(settings.contains("api_key: None"), "{settings}");
    }

    #[test]
    fn reads_the_log_level_from_flare_send_logs() {
        let env = laravel::config::Env::from_iter([("FLARE_SEND_LOGS", "warn")]);

        let section = Flare::from_env(&env);

        assert_eq!(section.send_logs, Some(Level::WARN));
    }

    #[test]
    fn a_log_level_that_does_not_parse_stops_the_app() {
        let env = laravel::config::Env::from_iter([("FLARE_SEND_LOGS", "loud")]);

        let _ = Flare::from_env(&env);

        assert!(env.validate().is_err());
    }

    #[test]
    fn sends_no_logs_without_flare_send_logs() {
        let section = Flare::from_env(&laravel::config::Env::default());

        assert_eq!(section.send_logs, None);
    }

    #[test]
    fn debug_hides_the_api_key_but_keeps_other_settings() {
        let section = Flare {
            key: Some("private-project-key".to_owned()),
            environment: Some("staging".to_owned()),
            ..Flare::default()
        };

        for debug in [format!("{section:?}"), format!("{section:#?}")] {
            assert!(!debug.contains("private-project-key"), "{debug}");
            assert!(debug.contains("<hidden>"), "{debug}");
            assert!(debug.contains("staging"), "{debug}");
        }
        assert_eq!(section.key.as_deref(), Some("private-project-key"));
        assert!(format!("{:?}", Flare::default()).contains("key: None"));
    }

    #[test]
    fn reports_queries_by_default() {
        let section = Flare::from_env(&laravel::config::Env::default());

        assert!(section.report_queries);
        assert!(Flare::default().report_queries);
    }

    #[test]
    fn flare_report_queries_turns_the_queries_off() {
        let env = laravel::config::Env::from_iter([("FLARE_REPORT_QUERIES", "false")]);

        let section = Flare::from_env(&env);

        assert!(!section.report_queries);
    }

    #[test]
    fn a_blank_text_counts_as_not_set() {
        assert_eq!(non_blank(Some(" \n")), None);
        assert_eq!(non_blank(None), None);
        assert_eq!(non_blank(Some(" key ")), Some("key"));
    }
}
