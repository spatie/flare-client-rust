//! Replaces the literals of an SQL text with `?`, so a query event never shows a
//! value.
//!
//! The SQL of a Laravel query has placeholders for the bound values. But an app
//! can still write a value in the SQL itself, like `where email = 'ann@example.com'`
//! in a raw query. For the `db.query.text` of a query span, Laravel replaces every
//! literal with `?`. Laravel 0.1.2 keeps that function private. This module
//! follows the same rules for literals, comments, identifiers and the
//! placeholders `?` and `$1`. So a query event and a query span show the same SQL
//! for these.
//!
//! One rule is different. Laravel has no rule for a numbered placeholder like
//! `?1`, so Laravel changes `?1` to `??`. This module keeps `?1`.

use laravel::db::Driver;

/// Returns `sql` with each literal replaced by `?`, and without comments.
///
/// A literal is a quoted string, a number, a hex or binary literal like `x'ff'`,
/// or a PostgreSQL dollar-quoted string like `$$text$$`. Placeholders like `?`,
/// `?1` and `$1` stay. Identifiers in double quotes or backticks stay, but MySQL
/// and MariaDB use double quotes for strings, so these drivers get a `?` there.
///
/// Returns `None` when the text does not parse, like with a quote that does not
/// end. The caller then drops the SQL, because the SQL can still have a value.
pub(super) fn without_literals(sql: &str, driver: Driver) -> Option<String> {
    let mysql = matches!(driver, Driver::MySql | Driver::MariaDb);
    let bytes = sql.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let after_word = at
            .checked_sub(1)
            .and_then(|before| bytes.get(before))
            .is_some_and(|&before| is_word(before));
        let next = bytes.get(at + 1).copied();
        let next_is_digit = next.is_some_and(|next| next.is_ascii_digit());
        let starts_number = byte.is_ascii_digit() || (byte == b'.' && next_is_digit);
        match byte {
            b'\'' => {
                at = string_end(bytes, at, b'\'', mysql)?;
                out.push(b'?');
            }
            b'"' if mysql => {
                at = string_end(bytes, at, b'"', true)?;
                out.push(b'?');
            }
            b'"' | b'`' => {
                let end = string_end(bytes, at, byte, false)?;
                out.extend_from_slice(bytes.get(at..end)?);
                at = end;
            }
            // A string with a prefix, like `x'ff'`, `b'01'`, `E'\n'` or `N'name'`.
            b'x' | b'X' | b'b' | b'B' | b'e' | b'E' | b'n' | b'N'
                if !after_word && next == Some(b'\'') =>
            {
                let backslashes = mysql || matches!(byte, b'e' | b'E');
                at = string_end(bytes, at + 1, b'\'', backslashes)?;
                out.push(b'?');
            }
            b'-' if next == Some(b'-') => at = line_end(bytes, at),
            b'#' if mysql => at = line_end(bytes, at),
            b'/' if next == Some(b'*') => {
                at = end_of(bytes, at + 2, b"*/")?;
                out.push(b' ');
            }
            b'?' | b'$' if next_is_digit && !after_word => {
                let end = at + 1 + count(bytes, at + 1, u8::is_ascii_digit);
                out.extend_from_slice(bytes.get(at..end)?);
                at = end;
            }
            b'$' if !after_word => {
                if let Some(tag) = dollar_tag(bytes, at) {
                    at = end_of(bytes, at + tag.len(), tag)?;
                    out.push(b'?');
                } else {
                    out.push(byte);
                    at += 1;
                }
            }
            _ if starts_number && !after_word => {
                at += number_length(bytes, at);
                out.push(b'?');
            }
            _ => {
                out.push(byte);
                at += 1;
            }
        }
    }

    // The scan copies whole characters, so `out` stays valid UTF-8.
    String::from_utf8(out).ok()
}

/// Returns `true` for a byte that can be part of a name, like `table2` or `ü`.
fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || !byte.is_ascii()
}

/// Returns how many bytes from `start` on match `matches`.
fn count(bytes: &[u8], start: usize, matches: fn(&u8) -> bool) -> usize {
    bytes.get(start..).map_or(0, |rest| {
        rest.iter().take_while(|byte| matches(byte)).count()
    })
}

/// Returns the position after the closing quote of the text that `quote` at
/// `start` opens. A doubled quote does not close the text, and a backslash skips
/// the next byte when `backslashes` is `true`. Returns `None` without a closing
/// quote.
fn string_end(bytes: &[u8], start: usize, quote: u8, backslashes: bool) -> Option<usize> {
    let mut at = start + 1;
    while let Some(&byte) = bytes.get(at) {
        let escaped = byte == b'\\' && backslashes;
        let doubled = byte == quote && bytes.get(at + 1) == Some(&quote);
        if escaped || doubled {
            at += 2;
        } else if byte == quote {
            return Some(at + 1);
        } else {
            at += 1;
        }
    }

    None
}

/// Returns the position of the line break after `start`, or the end of the text.
/// The line break stays in the SQL.
fn line_end(bytes: &[u8], start: usize) -> usize {
    bytes
        .get(start..)
        .and_then(|rest| rest.iter().position(|&byte| byte == b'\n'))
        .map_or(bytes.len(), |line_break| start + line_break)
}

/// Returns the position after the first `close` from `start` on, like the `*/`
/// of a comment. Returns `None` when the text has no `close` there.
fn end_of(bytes: &[u8], start: usize, close: &[u8]) -> Option<usize> {
    let found = bytes
        .get(start..)?
        .windows(close.len())
        .position(|window| window == close)?;

    Some(start + found + close.len())
}

/// Returns the tag of the dollar-quoted string at `start`, like `$$` for
/// `$$text$$` or `$tag$` for `$tag$text$tag$`. Returns `None` when the `$` at
/// `start` does not open such a string.
fn dollar_tag(bytes: &[u8], start: usize) -> Option<&[u8]> {
    let tag_end = start + 1 + count(bytes, start + 1, |byte| is_word(*byte));
    if bytes.get(tag_end) != Some(&b'$') {
        return None;
    }

    bytes.get(start..=tag_end)
}

/// Returns the length of the number at `start`: digits with an optional fraction
/// and exponent, like `1.5e3` or `.5`, or a hex or binary number, like `0xFF`.
fn number_length(bytes: &[u8], start: usize) -> usize {
    let prefixed = bytes.get(start) == Some(&b'0')
        && matches!(bytes.get(start + 1), Some(b'x' | b'X' | b'b' | b'B'))
        && bytes.get(start + 2).is_some();
    if prefixed {
        return 2 + count(bytes, start + 2, u8::is_ascii_hexdigit);
    }

    let mut length = count(bytes, start, u8::is_ascii_digit);
    if bytes.get(start + length) == Some(&b'.') {
        length += 1 + count(bytes, start + length + 1, u8::is_ascii_digit);
    }
    if matches!(bytes.get(start + length), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(bytes.get(start + length + 1), Some(b'+' | b'-')));
        let digits = count(bytes, start + length + 1 + sign, u8::is_ascii_digit);
        if digits > 0 {
            length += 1 + sign + digits;
        }
    }

    length
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redact(sql: &str, driver: Driver) -> Option<String> {
        without_literals(sql, driver)
    }

    #[test]
    fn replaces_strings_and_numbers_and_keeps_placeholders() {
        assert_eq!(
            redact(
                r#"select "id" from "users" where "email" = 'ann@example.com' and "age" > 41 and "id" = $1"#,
                Driver::Postgres
            )
            .as_deref(),
            Some(r#"select "id" from "users" where "email" = ? and "age" > ? and "id" = $1"#)
        );
    }

    #[test]
    fn keeps_sql_without_literals() {
        let sql = "select * from users where id = ? and team_id = ?1 and name = :name";

        assert_eq!(redact(sql, Driver::Sqlite).as_deref(), Some(sql));
    }

    #[test]
    fn replaces_every_kind_of_number() {
        assert_eq!(
            redact("select 1.5e3, .5, -7, 0xFF, 10E-2", Driver::Sqlite).as_deref(),
            Some("select ?, ?, -?, ?, ?")
        );
    }

    #[test]
    fn keeps_digits_inside_names() {
        assert_eq!(
            redact("select table2.col1, t_3 from t1", Driver::Postgres).as_deref(),
            Some("select table2.col1, t_3 from t1")
        );
    }

    #[test]
    fn a_doubled_quote_stays_inside_the_string() {
        assert_eq!(
            redact("select 'it''s', \"a\"\"b\"", Driver::Postgres).as_deref(),
            Some("select ?, \"a\"\"b\"")
        );
    }

    #[test]
    fn replaces_prefixed_and_dollar_quoted_strings() {
        assert_eq!(
            redact(
                "select x'ff', b'01', E'a\\'b', N'name', $$secret$$, $tag$a $$ b$tag$",
                Driver::Postgres
            )
            .as_deref(),
            Some("select ?, ?, ?, ?, ?, ?")
        );
    }

    #[test]
    fn mysql_quotes_strings_with_double_quotes_and_escapes_with_backslashes() {
        assert_eq!(
            redact(
                r#"select `t1`.`id` from `t1` where a = "secret" and b = 'it\'s' and c = 0xFF"#,
                Driver::MySql
            )
            .as_deref(),
            Some("select `t1`.`id` from `t1` where a = ? and b = ? and c = ?")
        );
        assert_eq!(
            redact(r#"select "secret""#, Driver::MariaDb).as_deref(),
            Some("select ?")
        );
    }

    #[test]
    fn removes_comments() {
        assert_eq!(
            redact(
                "select * from t -- token 'abc'\nwhere a = ? /* 42 */",
                Driver::Sqlite
            )
            .as_deref(),
            Some("select * from t \nwhere a = ?  ")
        );
        assert_eq!(
            redact("select ? # 99\n", Driver::MySql).as_deref(),
            Some("select ? \n")
        );
    }

    #[test]
    fn keeps_names_with_other_alphabets() {
        assert_eq!(
            redact("select größe2 from ü where 名前 = 'ann'", Driver::Postgres).as_deref(),
            Some("select größe2 from ü where 名前 = ?")
        );
    }

    #[test]
    fn text_that_does_not_parse_gives_nothing() {
        assert_eq!(redact("select 'secret", Driver::Postgres), None);
        assert_eq!(redact("select $$secret", Driver::Postgres), None);
        assert_eq!(redact("select /* secret", Driver::Sqlite), None);
        assert_eq!(redact(r#"select "secret"#, Driver::Sqlite), None);
        assert_eq!(redact(r"select 'a\'", Driver::MySql), None);
    }

    #[test]
    fn only_mysql_escapes_with_backslashes() {
        // PostgreSQL ends the first string after the backslash.
        assert_eq!(
            redact(r"select 'a\', 'secret'", Driver::Postgres).as_deref(),
            Some("select ?, ?")
        );
    }
}
