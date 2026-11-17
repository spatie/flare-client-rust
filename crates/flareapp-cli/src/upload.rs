//! Uploads debug files to Flare. The protocol is in `docs/rust-errors.md` of the
//! Flare app, under "Uploading debug files".
//!
//! An upload has three steps:
//!
//! 1. **Describe**: the tool sends the debug IDs, SHA-256 and size of each file to
//!    `POST /api/debug-files/uploads`. Flare answers with a signed upload URL for
//!    each file that it does not have yet.
//! 2. **Upload**: the tool sends each missing file with one `PUT` to its URL. The
//!    file goes straight to object storage, not through Flare.
//! 3. **Complete**: the tool tells Flare about each uploaded file, with
//!    `POST /api/debug-files/uploads/complete`. Flare checks the file and answers
//!    with warnings to show.
//!
//! A request that Flare refuses, like one with a wrong API key, fails the command.
//! When Flare or the storage can't be reached, even after retries, the command
//! prints a warning and succeeds, so an outage of Flare doesn't stop a deploy.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use anyhow::{Context, bail};
use debugid::DebugId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use ureq::tls::{RootCerts, TlsConfig};

use crate::debug_file::DebugFile;

/// The Flare URL that the tool uploads to by default.
pub(crate) const DEFAULT_ENDPOINT: &str = "https://flareapp.io";

/// The most files that one describe request may hold. A limit of Flare.
const MAX_FILES_PER_REQUEST: usize = 100;

/// The most debug IDs that one file may have. A limit of Flare.
const MAX_DEBUG_IDS_PER_FILE: usize = 32;

/// How long to wait before each new try of a request that failed for a temporary
/// reason. Three retries, like the SDK.
const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// One file to upload, with the debug IDs of all its objects. A universal macOS
/// binary has one object per CPU type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UploadFile {
    pub(crate) path: PathBuf,
    pub(crate) debug_ids: Vec<DebugId>,
    pub(crate) size: u64,
    pub(crate) sha256: String,
}

/// Groups the objects that discovery found by their file, and reads the size and
/// SHA-256 of each file.
///
/// # Errors
///
/// Fails when a file can't be read, or has more debug IDs than Flare accepts.
pub(crate) fn describe(objects: &[DebugFile]) -> anyhow::Result<Vec<UploadFile>> {
    let mut grouped: Vec<(PathBuf, Vec<DebugId>)> = Vec::new();
    for object in objects {
        match grouped.iter_mut().find(|(path, _)| *path == object.path) {
            Some((_, debug_ids)) => debug_ids.push(object.debug_id),
            None => grouped.push((object.path.clone(), vec![object.debug_id])),
        }
    }

    grouped
        .into_iter()
        .map(|(path, debug_ids)| {
            if debug_ids.len() > MAX_DEBUG_IDS_PER_FILE {
                bail!(
                    "{} has {} debug IDs, but Flare accepts at most {MAX_DEBUG_IDS_PER_FILE}",
                    path.display(),
                    debug_ids.len()
                );
            }

            let (size, sha256) =
                hash(&path).with_context(|| format!("cannot read {}", path.display()))?;
            Ok(UploadFile {
                path,
                debug_ids,
                size,
                sha256,
            })
        })
        .collect()
}

/// Returns the size and the SHA-256 of the file at `path`, as lowercase hex. Reads
/// the file in parts, because debug files can be hundreds of MB.
fn hash(path: &Path) -> io::Result<(u64, String)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut size = 0;

    loop {
        let read = file.read(&mut buffer)?;
        let Some(chunk) = buffer.get(..read).filter(|chunk| !chunk.is_empty()) else {
            break;
        };
        hasher.update(chunk);
        size += read as u64;
    }

    let mut sha256 = String::with_capacity(64);
    for byte in hasher.finalize() {
        let _ = write!(sha256, "{byte:02x}");
    }
    Ok((size, sha256))
}

/// How the upload ended, when Flare didn't refuse it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Every file is on Flare now.
    Done,
    /// Flare or the storage can't be reached. Some files may not be uploaded.
    Unavailable,
}

/// Sends `files` to Flare and prints one line per file on `out`.
///
/// # Errors
///
/// Fails when Flare refuses a request, for example for a wrong API key, an expired
/// upload or a file that doesn't match its description.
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
                writeln!(out, "already on Flare  {}", file.path.display())?;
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
}

/// The answer of Flare to the complete request.
#[derive(Debug, Default, Deserialize)]
struct CompleteResponse {
    #[serde(default)]
    warnings: Vec<String>,
}

/// Asks Flare which files of `batch` it doesn't have. Returns `None` when Flare
/// can't be reached.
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
            })
            .collect(),
    };

    let response = match post(api, "/api/debug-files/uploads", &request)? {
        Ok(response) => response,
        Err(failure) => {
            writeln!(
                out,
                "warning: Flare can't be reached ({failure}). The debug files were not uploaded."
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

    let uploaded = retry(api, || {
        match api.put_file(&target.upload_url, &file.path, file.size) {
            Ok(status) if is_success(status) => Ok(Attempt::Done(())),
            Ok(status) if is_temporary(status) => {
                Ok(Attempt::Temporary(format!("status {status}")))
            }
            Ok(status) => bail!(
                "the storage refused the upload of {path} with status {status}. Run the upload again"
            ),
            Err(error) if is_temporary_error(&error) => {
                Ok(Attempt::Temporary(format!("{error:#}")))
            }
            Err(error) => Err(error.context(format!("cannot upload {path}"))),
        }
    })?;
    if let Err(failure) = uploaded {
        writeln!(
            out,
            "warning: the storage can't be reached ({failure}). {path} was not uploaded."
        )?;
        return Ok(Outcome::Unavailable);
    }

    let request = serde_json::json!({ "debug_file_token": target.upload_token });
    let response = match post(api, "/api/debug-files/uploads/complete", &request)? {
        Ok(response) => response,
        Err(failure) => {
            writeln!(
                out,
                "warning: Flare can't be reached ({failure}). {path} was uploaded, but Flare \
                 didn't register it. Run the upload again."
            )?;
            return Ok(Outcome::Unavailable);
        }
    };
    let response: CompleteResponse = serde_json::from_str(&response).unwrap_or_default();

    let debug_ids: Vec<String> = file.debug_ids.iter().map(ToString::to_string).collect();
    writeln!(out, "uploaded          {path}  ({})", debug_ids.join(", "))?;
    for warning in response.warnings {
        writeln!(out, "warning: {warning}")?;
    }

    Ok(Outcome::Done)
}

/// One try of a request.
enum Attempt<T> {
    /// The request worked.
    Done(T),
    /// The request failed for a reason that may go away, like a server error.
    Temporary(String),
}

/// Runs `request` until it is done or fails for good, and tries again after a
/// temporary failure. Returns `Err` with the last failure when all tries failed.
fn retry<A, T, F>(api: &A, mut request: F) -> anyhow::Result<Result<T, String>>
where
    A: Api,
    F: FnMut() -> anyhow::Result<Attempt<T>>,
{
    let mut failure = String::new();
    let waits = RETRY_DELAYS.iter().map(|delay| Some(api.scale(*delay)));

    for wait in waits.chain([None]) {
        match request()? {
            Attempt::Done(value) => return Ok(Ok(value)),
            Attempt::Temporary(reason) => failure = reason,
        }
        if let Some(wait) = wait {
            thread::sleep(wait);
        }
    }

    Ok(Err(failure))
}

/// Sends `body` to `path` of the Flare API, and tries again after a temporary
/// failure. Returns the body of the answer, or `Err` with the last failure when
/// Flare can't be reached.
///
/// # Errors
///
/// Fails when Flare refuses the request.
fn post<A: Api, B: Serialize>(
    api: &A,
    path: &str,
    body: &B,
) -> anyhow::Result<Result<String, String>> {
    let body = serde_json::to_vec(body)?;

    retry(api, || match api.post(path, &body) {
        Ok(response) if is_success(response.status) => Ok(Attempt::Done(response.body)),
        Ok(response) if is_temporary(response.status) => {
            Ok(Attempt::Temporary(format!("status {}", response.status)))
        }
        Ok(response) => bail!("Flare refused the request: {}", refusal(&response)),
        Err(error) if is_temporary_error(&error) => Ok(Attempt::Temporary(format!("{error:#}"))),
        Err(error) => Err(error.context("cannot send the request to Flare")),
    })
}

/// Network failures may work on a later try. Other errors fail every time, like
/// a URL without a scheme, an API key that is not a valid header, or a file that
/// can't be read.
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

/// Server errors, rate limits and timeouts may work on a later try.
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
}

/// The HTTP requests of an upload. Tests replace it with a fake.
pub(crate) trait Api {
    /// Sends `body` as JSON to `path` of the Flare API, with the API key.
    fn post(&self, path: &str, body: &[u8]) -> anyhow::Result<HttpResponse>;

    /// Sends the file at `path`, which has `size` bytes, to a signed `url`. Returns
    /// the status.
    fn put_file(&self, url: &str, path: &Path, size: u64) -> anyhow::Result<u16>;

    /// Returns how long to wait instead of `delay` before a retry. Tests return
    /// zero.
    fn scale(&self, delay: Duration) -> Duration {
        delay
    }
}

/// The real HTTP client, built on `ureq`.
#[derive(Debug)]
pub(crate) struct UreqApi {
    agent: ureq::Agent,
    endpoint: String,
    key: String,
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
            .user_agent(concat!("flareapp-cli/", env!("CARGO_PKG_VERSION")))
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

        Ok(HttpResponse {
            status: response.status().as_u16(),
            body: response.body_mut().read_to_string().unwrap_or_default(),
        })
    }

    fn put_file(&self, url: &str, path: &Path, size: u64) -> anyhow::Result<u16> {
        let file = File::open(path).with_context(|| format!("cannot read {}", path.display()))?;

        // Object storage needs the length up front; it doesn't accept a chunked
        // body. The URL only signs the host, so no other headers are needed.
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
