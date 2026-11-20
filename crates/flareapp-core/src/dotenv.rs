//! Reads the `.env` file, so [`Config::new`](crate::Config::new) can take its
//! settings from there without the app loading the file first.
//!
//! The values are kept in memory only. They are never written to the process
//! environment, so the environment of the app doesn't change.

/// The variables of a `.env` file, in the order of the file.
#[derive(Debug, Default)]
pub(crate) struct DotenvFile {
    variables: Vec<(String, String)>,
    /// Why the file could not be read completely, when it has an error.
    error: Option<String>,
}

impl DotenvFile {
    /// Reads the `.env` file in the current folder, or in the nearest parent folder
    /// that has one. Returns an empty file when there is no `.env` file.
    #[cfg(feature = "dotenv")]
    pub(crate) fn find() -> Self {
        match dotenvy::dotenv_iter() {
            Ok(variables) => Self::read(variables),
            Err(error) if error.not_found() => Self::default(),
            Err(error) => Self {
                variables: Vec::new(),
                error: Some(error.to_string()),
            },
        }
    }

    /// Returns an empty file, because the `dotenv` feature is off.
    #[cfg(not(feature = "dotenv"))]
    pub(crate) fn find() -> Self {
        Self::default()
    }

    /// Reads variables until the end of the file, or until the first line that
    /// can't be parsed.
    #[cfg(feature = "dotenv")]
    fn read<I>(variables: I) -> Self
    where
        I: Iterator<Item = Result<(String, String), dotenvy::Error>>,
    {
        let mut file = Self::default();
        for variable in variables {
            match variable {
                Ok(variable) => file.variables.push(variable),
                Err(error) => {
                    file.error = Some(error.to_string());
                    break;
                }
            }
        }

        file
    }

    /// Returns the value of the variable `name`. When the file sets it more than
    /// once, the first value wins, as when `dotenvy` loads the file.
    pub(crate) fn get(&self, name: &str) -> Option<String> {
        self.variables
            .iter()
            .find(|(variable, _)| variable == name)
            .map(|(_, value)| value.clone())
    }

    /// Returns why the file could not be read completely.
    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn from_variables<const N: usize>(variables: [(&str, &str); N]) -> Self {
        Self {
            variables: variables
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            error: None,
        }
    }
}

#[cfg(all(test, feature = "dotenv"))]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn parse(contents: &str) -> DotenvFile {
        DotenvFile::read(dotenvy::Iter::new(Cursor::new(contents)))
    }

    #[test]
    fn reads_variables() {
        let file = parse("# Flare\nFLARE_KEY=secret\nexport FLARE_ENVIRONMENT=\"staging\"\n");

        assert_eq!(file.get("FLARE_KEY").as_deref(), Some("secret"));
        assert_eq!(file.get("FLARE_ENVIRONMENT").as_deref(), Some("staging"));
        assert_eq!(file.get("FLARE_ENDPOINT"), None);
        assert_eq!(file.error(), None);
    }

    #[test]
    fn first_value_wins() {
        let file = parse("FLARE_KEY=first\nFLARE_KEY=second\n");

        assert_eq!(file.get("FLARE_KEY").as_deref(), Some("first"));
    }

    #[test]
    fn stops_at_an_invalid_line() {
        let file = parse("FLARE_KEY=secret\nnot valid\nFLARE_ENVIRONMENT=staging\n");

        assert_eq!(file.get("FLARE_KEY").as_deref(), Some("secret"));
        assert_eq!(file.get("FLARE_ENVIRONMENT"), None);
        assert!(file.error().is_some());
    }
}
