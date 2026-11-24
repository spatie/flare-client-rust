//! Uploads debug files to Flare. The protocol is in `docs/rust-errors.md` of the
//! Flare app, under "Uploading debug files".
//!
//! An upload has three steps:
//!
//! 1. **Describe**: the tool sends the debug IDs, SHA-256 and size of each file to
//!    `POST /api/debug-files/uploads`, and the size of a copy compressed with zstd.
//!    Flare answers with a signed upload URL for each file that it does not have
//!    yet, and says if it wants the compressed copy.
//! 2. **Upload**: the tool sends each missing file with one `PUT` to its URL. The
//!    file goes straight to object storage, not through Flare.
//! 3. **Complete**: the tool tells Flare about each uploaded file, with
//!    `POST /api/debug-files/uploads/complete`. Flare checks the file and answers
//!    with warnings to show.
//!
//! A request that Flare refuses, like one with a wrong API key, fails the command.
//! When Flare or the storage cannot be reached, also after retries, the command
//! prints a warning and succeeds, so an outage of Flare does not stop a deploy.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime};

use anyhow::{Context, anyhow, bail};
use debugid::DebugId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use ureq::tls::{RootCerts, TlsConfig};

use crate::debug_file::DebugObject;

/// The Flare URL that the tool uploads to by default.
pub(crate) const DEFAULT_ENDPOINT: &str = "https://flareapp.io";

/// The most files that one describe request can hold. A limit of Flare.
const MAX_FILES_PER_REQUEST: usize = 100;

/// The most debug IDs that one file can have. A limit of Flare.
const MAX_DEBUG_IDS_PER_FILE: usize = 32;

/// How long to wait before each new try of a request that failed for a temporary
/// reason. The tool makes three retries, as the SDK does. When Flare answers
/// with status 429 or 503 and a `Retry-After` header, the tool waits as long as
/// the header says. That wait replaces the delay for that retry.
const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// The longest wait that the tool accepts from a `Retry-After` header. When the
/// header asks for more, the tool waits this long. This limit stops a deploy
/// from waiting for minutes.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// The zstd level of the compressed copies. Level 3, the default of zstd, makes
/// debug files 4 to 5 times smaller in a fraction of a second. Higher levels gain
/// little and take far longer.
const ZSTD_LEVEL: i32 = 3;

/// The name of zstd in the protocol, in `compressed_sizes` and `compression`.
const ZSTD: &str = "zstd";

/// One file to upload, with the debug IDs of all its objects. A universal macOS
/// binary has one object per CPU type.
///
/// `size` and `sha256` describe the file itself, also when the tool uploads the
/// compressed copy. Flare uses them to recognize a file that it already has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UploadFile {
    pub(crate) path: PathBuf,
    pub(crate) debug_ids: Vec<DebugId>,
    pub(crate) size: u64,
    pub(crate) sha256: String,
    /// A copy compressed with zstd, when that copy is smaller than the file.
    pub(crate) zstd: Option<CompressedCopy>,
}

/// A copy of a debug file, compressed with zstd, in the temporary folder of
/// [`Prepared`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompressedCopy {
    pub(crate) path: PathBuf,
    pub(crate) size: u64,
}

/// The files to upload, with the temporary folder that holds their compressed
/// copies.
///
/// The copies exist as long as this value exists. Dropping it removes the folder,
/// so the files cannot outlive their copies.
#[derive(Debug)]
pub(crate) struct Prepared {
    pub(crate) files: Vec<UploadFile>,
    _copies: TempDir,
}

/// Prepares the objects that discovery found for the upload. Groups the objects
/// by their file, reads the size and SHA-256 of each file, and writes a copy
/// compressed with zstd to a new temporary folder.
///
/// # Errors
///
/// Fails when the temporary folder cannot be created, a file cannot be read, a
/// copy cannot be written, or a file has more debug IDs than Flare accepts.
pub(crate) fn prepare(objects: &[DebugObject]) -> anyhow::Result<Prepared> {
    let copies = tempfile::tempdir().context("cannot create a temporary folder")?;

    let files = group_by_file(objects)
        .into_iter()
        .enumerate()
        .map(|(index, (path, debug_ids))| prepare_file(index, path, debug_ids, copies.path()))
        .collect::<anyhow::Result<_>>()?;

    Ok(Prepared {
        files,
        _copies: copies,
    })
}

/// Groups `objects` by the file that holds them, in the order that discovery
/// found them. Returns the path of each file with the debug IDs of its objects.
fn group_by_file(objects: &[DebugObject]) -> Vec<(PathBuf, Vec<DebugId>)> {
    let mut grouped: Vec<(PathBuf, Vec<DebugId>)> = Vec::new();
    for object in objects {
        match grouped.iter_mut().find(|(path, _)| *path == object.path) {
            Some((_, debug_ids)) => debug_ids.push(object.debug_id),
            None => grouped.push((object.path.clone(), vec![object.debug_id])),
        }
    }

    grouped
}

/// Reads the file at `path` and writes its compressed copy to `temp_folder`.
/// `index` is the number of the file in the upload, and it names the copy.
fn prepare_file(
    index: usize,
    path: PathBuf,
    debug_ids: Vec<DebugId>,
    temp_folder: &Path,
) -> anyhow::Result<UploadFile> {
    if debug_ids.len() > MAX_DEBUG_IDS_PER_FILE {
        bail!(
            "{} has {} debug IDs, but Flare accepts at most {MAX_DEBUG_IDS_PER_FILE}",
            path.display(),
            debug_ids.len()
        );
    }

    // Name each copy by its number, because debug files in different folders can
    // have the same name.
    let zstd_path = temp_folder.join(format!("{index}.zst"));
    let summary =
        read_file(&path, &zstd_path).with_context(|| format!("cannot read {}", path.display()))?;

    Ok(UploadFile {
        path,
        debug_ids,
        size: summary.size,
        sha256: summary.sha256,
        zstd: (summary.compressed_size < summary.size).then_some(CompressedCopy {
            path: zstd_path,
            size: summary.compressed_size,
        }),
    })
}

/// What [`read_file`] learns about a file.
#[derive(Debug, PartialEq, Eq)]
struct FileSummary {
    size: u64,
    /// The SHA-256 of the file, as lowercase hex.
    sha256: String,
    /// The size of the copy compressed with zstd.
    compressed_size: u64,
}

/// Reads the file at `path` once: returns its size and SHA-256, and writes a copy
/// compressed with zstd to `zstd_path`. Reads the file in parts, because debug
/// files can be hundreds of MB.
///
/// The copy holds the size of the file and a checksum, so the reader can check
/// that it decompressed the whole file without errors.
fn read_file(path: &Path, zstd_path: &Path) -> io::Result<FileSummary> {
    let mut file = File::open(path)?;
    let expected_size = file.metadata()?.len();

    let mut encoder = zstd::Encoder::new(File::create(zstd_path)?, ZSTD_LEVEL)?;
    encoder.include_checksum(true)?;
    encoder.set_pledged_src_size(Some(expected_size))?;

    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut size = 0;

    loop {
        let read = file.read(&mut buffer)?;
        let Some(chunk) = buffer.get(..read).filter(|chunk| !chunk.is_empty()) else {
            break;
        };
        hasher.update(chunk);
        encoder.write_all(chunk)?;
        size += read as u64;
    }

    // The zstd frame already holds `expected_size`, from `set_pledged_src_size`.
    // If the file changed during the read, `encoder.finish()` also fails, but
    // with a less clear message.
    if size != expected_size {
        return Err(io::Error::other("the file changed while it was read"));
    }
    let compressed_size = encoder.finish()?.metadata()?.len();

    let mut sha256 = String::with_capacity(64);
    for byte in hasher.finalize() {
        let _ = write!(sha256, "{byte:02x}");
    }

    Ok(FileSummary {
        size,
        sha256,
        compressed_size,
    })
}

/// Formats one line of the upload output: `label` in a column of 18 characters,
/// then `text`. The column puts the paths of all lines under each other.
pub(crate) fn output_line(label: &str, text: impl fmt::Display) -> String {
    format!("{label:<18}{text}")
}

/// How the upload ended, when Flare did not refuse it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Every file is on Flare now.
    Done,
    /// Flare or the storage cannot be reached. The tool stopped, so the remaining
    /// files are not uploaded.
    Unavailable,
}

/// Sends `files` to Flare and prints one line per file on `out`.
///
/// # Errors
///
/// Fails when Flare refuses a request, for example for a wrong API key, an expired
/// upload or a file that does not match its description.
pub(crate) fn upload<A: Api, W: Write>(
    api: &A,
    files: &[UploadFile],
    out: &mut W,
) -> anyhow::Result<Outcome> {
    for batch in files.chunks(MAX_FILES_PER_REQUEST) {
        let Some(answers) = describe_batch(api, batch, out)? else {
            return Ok(Outcome::Unavailable);
        };

        for (file, answer) in batch.iter().zip(answers) {
            let Some(target) = answer.debug_file else {
                writeln!(
                    out,
                    "{}",
                    output_line("already on Flare", file.path.display())
                )?;
                continue;
            };

            if upload_file(api, file, &target, out)? == Outcome::Unavailable {
                return Ok(Outcome::Unavailable);
            }
        }
    }

    Ok(Outcome::Done)
}

/// The body of the describe request.
#[derive(Debug, Serialize)]
struct DescribeRequest<'a> {
    files: Vec<FileDescription<'a>>,
}

#[derive(Debug, Serialize)]
struct FileDescription<'a> {
    debug_ids: Vec<String>,
    sha256: &'a str,
    size: u64,
    /// Offers the compressed copies: the size of each copy, by the name of its
    /// algorithm, like `{"zstd": 143201554}`. Flare ignores an algorithm that it
    /// does not accept, and an older Flare ignores the whole field.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    compressed_sizes: BTreeMap<&'static str, u64>,
}

/// The answer of Flare to the describe request.
#[derive(Debug, Deserialize)]
struct DescribeResponse {
    files: Vec<FileAnswer>,
}

/// The answer for one file, in the same order as the request.
#[derive(Debug, Deserialize)]
struct FileAnswer {
    /// `None` when Flare has the file already.
    debug_file: Option<UploadTarget>,
}

#[derive(Debug, Deserialize)]
struct UploadTarget {
    upload_token: String,
    upload_url: String,
    /// The algorithm of the compressed copy that Flare wants, like `zstd`. `None`
    /// means the file itself. An older Flare does not send this field.
    ///
    /// A string and not an enum, so an algorithm that this version of the tool
    /// does not know gives a clear error for its file.
    #[serde(default)]
    compression: Option<String>,
}

/// The answer of Flare to the complete request.
#[derive(Debug, Default, Deserialize)]
struct CompleteResponse {
    #[serde(default)]
    warnings: Vec<String>,
}

/// Asks Flare which files of `batch` it does not have. Returns `None` when Flare
/// cannot be reached.
fn describe_batch<A: Api, W: Write>(
    api: &A,
    batch: &[UploadFile],
    out: &mut W,
) -> anyhow::Result<Option<Vec<FileAnswer>>> {
    let request = DescribeRequest {
        files: batch
            .iter()
            .map(|file| FileDescription {
                debug_ids: file.debug_ids.iter().map(ToString::to_string).collect(),
                sha256: &file.sha256,
                size: file.size,
                compressed_sizes: file.zstd.iter().map(|copy| (ZSTD, copy.size)).collect(),
            })
            .collect(),
    };

    let response = match post(api, "/api/debug-files/uploads", &request)? {
        Reply::Done(response) => response,
        Reply::Unreachable(failure) => {
            writeln!(
                out,
                "warning: Flare cannot be reached ({failure}). The debug files were not uploaded."
            )?;
            return Ok(None);
        }
    };

    let response: DescribeResponse =
        serde_json::from_str(&response).context("Flare sent an answer that is not valid")?;
    if response.files.len() != batch.len() {
        bail!(
            "Flare answered for {} files, but the tool asked about {}",
            response.files.len(),
            batch.len()
        );
    }

    Ok(Some(response.files))
}

/// Uploads one file to `target` and completes it.
fn upload_file<A: Api, W: Write>(
    api: &A,
    file: &UploadFile,
    target: &UploadTarget,
    out: &mut W,
) -> anyhow::Result<Outcome> {
    let path = file.path.display();

    if let Reply::Unreachable(failure) = put_with_retries(api, file, target)? {
        writeln!(
            out,
            "warning: the storage cannot be reached ({failure}). {path} was not uploaded."
        )?;
        return Ok(Outcome::Unavailable);
    }

    let warnings = match complete(api, target)? {
        Reply::Done(warnings) => warnings,
        Reply::Unreachable(failure) => {
            writeln!(
                out,
                "warning: Flare cannot be reached ({failure}). {path} was uploaded, but Flare \
                 did not register it. Run the upload again."
            )?;
            return Ok(Outcome::Unavailable);
        }
    };

    let debug_ids: Vec<String> = file.debug_ids.iter().map(ToString::to_string).collect();
    let text = format!("{path}  ({})", debug_ids.join(", "));
    writeln!(out, "{}", output_line("uploaded", text))?;
    for warning in warnings {
        writeln!(out, "warning: {warning}")?;
    }

    Ok(Outcome::Done)
}

/// Returns the path and the size of the version of `file` that Flare asked for
/// in `target`: the file itself, or its compressed copy.
///
/// # Errors
///
/// Fails when Flare asks for a compressed copy that the tool did not offer.
fn upload_source<'a>(
    file: &'a UploadFile,
    target: &UploadTarget,
) -> anyhow::Result<(&'a Path, u64)> {
    match (target.compression.as_deref(), &file.zstd) {
        (None, _) => Ok((&file.path, file.size)),
        (Some(ZSTD), Some(copy)) => Ok((&copy.path, copy.size)),
        (Some(algorithm), _) => bail!(
            "Flare asked for a copy of {} compressed with {algorithm}, but the tool did not offer one",
            file.path.display()
        ),
    }
}

/// Sends `file` to the signed URL of `target`, and tries again after a temporary
/// failure. Sends the version that Flare asked for, see [`upload_source`].
///
/// # Errors
///
/// Fails when Flare asks for a copy that the tool did not offer, or when the
/// storage refuses the file.
fn put_with_retries<A: Api>(
    api: &A,
    file: &UploadFile,
    target: &UploadTarget,
) -> anyhow::Result<Reply<()>> {
    let path = file.path.display();
    let (source, size) = upload_source(file, target)?;

    retry(api, || {
        match api.put_file(&target.upload_url, source, size) {
            Ok(status) => attempt_from_status(status, (), None, |()| {
                anyhow!(
                    "the storage refused the upload of {path} with status {status}. Run the upload again"
                )
            }),
            Err(error) => attempt_from_error(error, format!("cannot upload {path}")),
        }
    })
}

/// Tells Flare that the file of `target` is uploaded, and tries again after a
/// temporary failure. Returns the warnings that Flare found in the file.
///
/// # Errors
///
/// Fails when Flare refuses the request, for example when the file does not
/// match its description.
fn complete<A: Api>(api: &A, target: &UploadTarget) -> anyhow::Result<Reply<Vec<String>>> {
    let request = serde_json::json!({ "debug_file_token": target.upload_token });
    let reply = post(api, "/api/debug-files/uploads/complete", &request)?;

    Ok(reply.map(|body| {
        let response: CompleteResponse = serde_json::from_str(&body).unwrap_or_default();

        response.warnings
    }))
}

/// One try of a request.
enum Attempt<T> {
    /// The request worked.
    Done(T),
    /// The request failed for a reason that a later try can fix, like a server
    /// error. The value holds the reason for the failure. The value also holds the wait
    /// that the server asked for in a `Retry-After` header, if the answer had one.
    Temporary(String, Option<Duration>),
}

/// How a request ended after all its tries.
///
/// A refusal of Flare or the storage is not a `Reply`. The functions that return
/// a `Reply` return an `Err` for a refusal, because a refusal fails the command.
enum Reply<T> {
    /// The request worked.
    Done(T),
    /// Flare or the storage cannot be reached, also after all retries. Holds the
    /// reason of the last failure.
    Unreachable(String),
}

impl<T> Reply<T> {
    /// Changes the value of a request that worked with `change`.
    fn map<U>(self, change: impl FnOnce(T) -> U) -> Reply<U> {
        match self {
            Self::Done(value) => Reply::Done(change(value)),
            Self::Unreachable(reason) => Reply::Unreachable(reason),
        }
    }
}

/// Runs `request` until it is done or fails for good, and tries again after a
/// temporary failure.
///
/// The first try runs at once. Each retry first waits for its delay from
/// [`RETRY_DELAYS`]. No wait follows the last try. When the failed try has a
/// `Retry-After` wait, that wait replaces the delay. The wait
/// is never longer than [`MAX_RETRY_AFTER`].
///
/// # Errors
///
/// Fails when `request` fails for good, for example when Flare refuses it.
fn retry<A, T, F>(api: &A, mut request: F) -> anyhow::Result<Reply<T>>
where
    A: Api,
    F: FnMut() -> anyhow::Result<Attempt<T>>,
{
    let mut attempt = request()?;
    for delay in RETRY_DELAYS {
        if let Attempt::Done(_) = attempt {
            break;
        }
        let delay = match &attempt {
            Attempt::Temporary(_, Some(retry_after)) => (*retry_after).min(MAX_RETRY_AFTER),
            _ => delay,
        };
        thread::sleep(api.retry_delay(delay));
        attempt = request()?;
    }

    Ok(match attempt {
        Attempt::Done(value) => Reply::Done(value),
        Attempt::Temporary(reason, _) => Reply::Unreachable(reason),
    })
}

/// Sends `body` to `path` of the Flare API, and tries again after a temporary
/// failure. Returns the body of the answer, or [`Reply::Unreachable`] when Flare
/// cannot be reached.
///
/// # Errors
///
/// Fails when Flare refuses the request.
fn post<A: Api, B: Serialize>(api: &A, path: &str, body: &B) -> anyhow::Result<Reply<String>> {
    let body = serde_json::to_vec(body)?;

    let reply = retry(api, || match api.post(path, &body) {
        Ok(response) => {
            let retry_after = response.retry_after;

            attempt_from_status(response.status, response, retry_after, |response| {
                anyhow!("Flare refused the request: {}", refusal(&response))
            })
        }
        Err(error) => attempt_from_error(error, "cannot send the request to Flare"),
    })?;

    Ok(reply.map(|response| response.body))
}

/// Turns the status of an answer into one try. A 2xx status gives `value`, and a
/// status that a later try can fix is temporary. `retry_after` is the wait that
/// the server asked for. A temporary status keeps this wait only when the status
/// is 429 or 503.
///
/// # Errors
///
/// Fails with the error that `refused` makes from `value` for every other
/// status, because a retry does not change the answer.
fn attempt_from_status<T>(
    status: u16,
    value: T,
    retry_after: Option<Duration>,
    refused: impl FnOnce(T) -> anyhow::Error,
) -> anyhow::Result<Attempt<T>> {
    if is_success(status) {
        Ok(Attempt::Done(value))
    } else if is_temporary(status) {
        let retry_after = retry_after.filter(|_| matches!(status, 429 | 503));

        Ok(Attempt::Temporary(format!("status {status}"), retry_after))
    } else {
        Err(refused(value))
    }
}

/// Turns a request that failed without an answer into one try. A network
/// failure is temporary.
///
/// # Errors
///
/// Returns every other error with `context`, because it fails on every try.
fn attempt_from_error<T, C>(error: anyhow::Error, context: C) -> anyhow::Result<Attempt<T>>
where
    C: fmt::Display + Send + Sync + 'static,
{
    if is_temporary_error(&error) {
        Ok(Attempt::Temporary(format!("{error:#}"), None))
    } else {
        Err(error.context(context))
    }
}

/// Returns whether a later try can fix `error`, like a network failure. Other
/// errors fail every time, like a URL without a scheme, an API key that is not a
/// valid header, or a file that cannot be read.
fn is_temporary_error(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<ureq::Error>(),
        Some(
            ureq::Error::Io(_)
                | ureq::Error::Timeout(_)
                | ureq::Error::HostNotFound
                | ureq::Error::ConnectionFailed
                | ureq::Error::ConnectProxyFailed(_)
        )
    )
}

fn is_success(status: u16) -> bool {
    (200..300).contains(&status)
}

/// Returns whether a later try can fix an answer with `status`: a server error,
/// a rate limit or a timeout.
fn is_temporary(status: u16) -> bool {
    status >= 500 || status == 408 || status == 429
}

/// Explains why Flare refused a request, from Laravel's JSON error body.
fn refusal(response: &HttpResponse) -> String {
    let json: Value = serde_json::from_str(&response.body).unwrap_or_default();
    let reason = json
        .get("errors")
        .and_then(Value::as_object)
        .and_then(|errors| errors.values().next())
        .and_then(|messages| messages.get(0))
        .and_then(Value::as_str)
        .or_else(|| json.get("message").and_then(Value::as_str));

    match reason {
        Some(reason) => format!("{reason} (status {})", response.status),
        None => format!("status {}", response.status),
    }
}

/// An answer from the Flare API.
#[derive(Debug)]
pub(crate) struct HttpResponse {
    pub(crate) status: u16,
    pub(crate) body: String,
    /// The wait from the `Retry-After` header. This is `None` when the answer has
    /// no header, or when the header value is not valid.
    pub(crate) retry_after: Option<Duration>,
}

/// Turns the value of a `Retry-After` header into a wait. The value must be a
/// number of seconds or an HTTP date. For any other value, the function returns
/// `None`. A date in the past gives a wait of zero.
///
/// This function is a copy of `parse_retry_after` in
/// `flareapp-core/src/transport.rs`, because the CLI does not depend on
/// `flareapp-core`. Keep both copies the same.
fn parse_retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();

    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }

    let date = httpdate::parse_http_date(value).ok()?;

    Some(date.duration_since(SystemTime::now()).unwrap_or_default())
}

/// The HTTP requests of an upload. Tests replace it with a fake.
pub(crate) trait Api {
    /// Sends `body` as JSON to `path` of the Flare API, with the API key.
    fn post(&self, path: &str, body: &[u8]) -> anyhow::Result<HttpResponse>;

    /// Sends the file at `path`, which has `size` bytes, to a signed `url`. Returns
    /// the status.
    fn put_file(&self, url: &str, path: &Path, size: u64) -> anyhow::Result<u16>;

    /// Returns the wait before a retry. `delay` is the wait from
    /// [`RETRY_DELAYS`]. Tests return zero, so they do not wait.
    fn retry_delay(&self, delay: Duration) -> Duration {
        delay
    }
}

/// The real HTTP client, built on `ureq`.
pub(crate) struct UreqApi {
    agent: ureq::Agent,
    endpoint: String,
    key: String,
}

impl fmt::Debug for UreqApi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UreqApi")
            .field("agent", &self.agent)
            .field("endpoint", &self.endpoint)
            .field("key", &"<hidden>")
            .finish()
    }
}

impl UreqApi {
    /// Creates a client for the Flare API at `endpoint`, like
    /// `https://flareapp.io`, with the private API key of a project.
    ///
    /// Certificates are checked against the trust store of the operating system,
    /// so local development certificates and company proxies work too.
    pub(crate) fn new(endpoint: &str, key: String) -> Self {
        let tls = TlsConfig::builder()
            .root_certs(RootCerts::PlatformVerifier)
            .build();

        // No total timeout: a large file can take minutes. Flare checks a file in
        // `complete` for up to 90 seconds.
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(120)))
            .http_status_as_error(false)
            .user_agent(concat!("cargo-flareapp/", env!("CARGO_PKG_VERSION")))
            .tls_config(tls)
            .build()
            .new_agent();

        Self {
            agent,
            endpoint: endpoint.trim_end_matches('/').to_owned(),
            key,
        }
    }
}

impl Api for UreqApi {
    fn post(&self, path: &str, body: &[u8]) -> anyhow::Result<HttpResponse> {
        let mut response = self
            .agent
            .post(format!("{}{path}", self.endpoint))
            .header("x-api-token", &self.key)
            .header("accept", "application/json")
            .header("content-type", "application/json")
            .send(body)?;

        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(parse_retry_after);

        Ok(HttpResponse {
            status: response.status().as_u16(),
            body: response.body_mut().read_to_string()?,
            retry_after,
        })
    }

    fn put_file(&self, url: &str, path: &Path, size: u64) -> anyhow::Result<u16> {
        let file = File::open(path).with_context(|| format!("cannot read {}", path.display()))?;

        // Object storage needs the length up front and refuses a chunked body.
        // The URL only signs the host, so no other headers are needed.
        let response = self
            .agent
            .put(url)
            .header("content-length", size.to_string())
            .send(file)?;

        Ok(response.status().as_u16())
    }
}

#[cfg(test)]
mod tests;
