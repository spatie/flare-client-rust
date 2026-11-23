use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::str::FromStr;
use std::thread;

use super::*;
use crate::fixture::object;
use serde_json::json;

const DEBUG_ID: &str = "1c877035-9424-3a67-aa37-a2c7360781ed";
const OTHER_DEBUG_ID: &str = "8d6a8e1d-6b1c-3f4b-9a51-2f0c1b0e7c44";

/// Answers requests from lists of prepared answers, and remembers the requests.
#[derive(Default)]
struct FakeApi {
    post_answers: RefCell<VecDeque<anyhow::Result<HttpResponse>>>,
    put_answers: RefCell<VecDeque<anyhow::Result<u16>>>,
    posts: RefCell<Vec<(String, Value)>>,
    puts: RefCell<Vec<(String, PathBuf, u64)>>,
    waits: RefCell<Vec<Duration>>,
}

impl FakeApi {
    fn answer(self, status: u16, body: &Value) -> Self {
        self.post_answers.borrow_mut().push_back(Ok(HttpResponse {
            status,
            body: body.to_string(),
            retry_after: None,
        }));

        self
    }

    /// Queues an answer with `status` and a `Retry-After` header of `seconds`.
    /// The next request receives this answer.
    fn answer_retry_after(self, status: u16, seconds: u64) -> Self {
        self.post_answers.borrow_mut().push_back(Ok(HttpResponse {
            status,
            body: "{}".to_owned(),
            retry_after: Some(Duration::from_secs(seconds)),
        }));

        self
    }

    /// Fails the next request, as if the network broke.
    fn fail(self, error: &str) -> Self {
        let error = ureq::Error::Io(io::Error::other(error.to_owned()));
        self.post_answers.borrow_mut().push_back(Err(error.into()));

        self
    }

    /// Fails the next request with an error that a retry does not fix.
    fn fail_for_good(self, error: ureq::Error) -> Self {
        self.post_answers.borrow_mut().push_back(Err(error.into()));

        self
    }

    fn answer_put(self, status: u16) -> Self {
        self.put_answers.borrow_mut().push_back(Ok(status));

        self
    }

    fn posted_paths(&self) -> Vec<String> {
        self.posts
            .borrow()
            .iter()
            .map(|(path, _)| path.clone())
            .collect()
    }
}

impl Api for FakeApi {
    fn post(&self, path: &str, body: &[u8]) -> anyhow::Result<HttpResponse> {
        let body = serde_json::from_slice(body).unwrap();
        self.posts.borrow_mut().push((path.to_owned(), body));

        self.post_answers
            .borrow_mut()
            .pop_front()
            .expect("an answer for each request")
    }

    fn put_file(&self, url: &str, path: &Path, size: u64) -> anyhow::Result<u16> {
        self.puts
            .borrow_mut()
            .push((url.to_owned(), path.to_owned(), size));

        self.put_answers
            .borrow_mut()
            .pop_front()
            .expect("an answer for each upload")
    }

    fn retry_delay(&self, delay: Duration) -> Duration {
        self.waits.borrow_mut().push(delay);

        Duration::ZERO
    }
}

fn file(path: &str) -> UploadFile {
    UploadFile {
        path: PathBuf::from(path),
        debug_ids: vec![DebugId::from_str(DEBUG_ID).unwrap()],
        size: 363,
        sha256: "9f2c".repeat(16),
        zstd: None,
    }
}

/// A file with a compressed copy of 80 bytes.
fn compressed_file(path: &str) -> UploadFile {
    UploadFile {
        zstd: Some(CompressedCopy {
            path: PathBuf::from("/tmp/upload/0.zst"),
            size: 80,
        }),
        ..file(path)
    }
}

fn missing() -> Value {
    json!({
        "files": [{
            "debug_ids": [DEBUG_ID],
            "debug_file": { "upload_token": "token-1", "upload_url": "https://storage.test/1" },
        }],
    })
}

/// Like [`missing`], with Flare asking for the compressed copy, or for the file
/// itself when `compression` is `null`.
fn missing_with(compression: &Value) -> Value {
    json!({
        "files": [{
            "debug_ids": [DEBUG_ID],
            "debug_file": {
                "upload_token": "token-1",
                "upload_url": "https://storage.test/1",
                "compression": compression,
            },
        }],
    })
}

/// Runs an upload of `files` and returns its result and output.
fn run(api: &FakeApi, files: &[UploadFile]) -> (anyhow::Result<Outcome>, String) {
    let mut out = Vec::new();
    let result = upload(api, files, &mut out);

    (result, String::from_utf8(out).unwrap())
}

#[test]
fn reads_the_size_and_sha256_of_a_file() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("app.debug");
    std::fs::write(&path, "abc").unwrap();

    let summary = read_file(&path, &folder.path().join("app.zst")).unwrap();

    assert_eq!(summary.size, 3);
    assert_eq!(
        summary.sha256,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn writes_a_compressed_copy_that_decompresses_to_the_file() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("app.debug");
    let contents = "debug info ".repeat(10_000);
    std::fs::write(&path, &contents).unwrap();
    let zstd_path = folder.path().join("app.zst");

    let summary = read_file(&path, &zstd_path).unwrap();

    let compressed = std::fs::read(&zstd_path).unwrap();
    assert_eq!(summary.compressed_size, compressed.len() as u64);
    assert_eq!(
        zstd::decode_all(compressed.as_slice()).unwrap(),
        contents.as_bytes()
    );
    assert_eq!(
        zstd::zstd_safe::get_frame_content_size(&compressed).unwrap(),
        Some(contents.len() as u64)
    );
    // Bit 2 of the frame header descriptor, after the 4 magic bytes.
    assert_ne!(compressed[4] & 0b100, 0, "the frame has a checksum");
}

#[test]
fn offers_the_compressed_copy_only_when_it_is_smaller() {
    let folder = tempfile::tempdir().unwrap();
    let large = folder.path().join("large.debug");
    let tiny = folder.path().join("tiny.debug");
    std::fs::write(&large, "debug info ".repeat(10_000)).unwrap();
    std::fs::write(&tiny, "abc").unwrap();

    let prepared = prepare(&[
        object(large.to_str().unwrap(), DEBUG_ID),
        object(tiny.to_str().unwrap(), OTHER_DEBUG_ID),
    ])
    .unwrap();

    let files = &prepared.files;
    let copy = files[0].zstd.as_ref().unwrap();
    assert!(copy.path.ends_with("0.zst"), "{}", copy.path.display());
    assert!(
        copy.size < files[0].size,
        "the copy has {} bytes and the file {}",
        copy.size,
        files[0].size
    );
    assert_eq!(files[1].zstd, None);
}

#[test]
fn keeps_the_compressed_copies_while_the_prepared_files_exist() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("app.debug");
    std::fs::write(&path, "debug info ".repeat(10_000)).unwrap();

    let prepared = prepare(&[object(path.to_str().unwrap(), DEBUG_ID)]).unwrap();

    let copy = prepared.files[0].zstd.as_ref().unwrap();
    assert!(copy.path.is_file(), "{}", copy.path.display());
}

#[test]
fn removes_the_compressed_copies_when_the_prepared_files_are_dropped() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("app.debug");
    std::fs::write(&path, "debug info ".repeat(10_000)).unwrap();
    let prepared = prepare(&[object(path.to_str().unwrap(), DEBUG_ID)]).unwrap();
    let copy = prepared.files[0].zstd.clone().unwrap();

    drop(prepared);

    assert!(!copy.path.exists(), "{}", copy.path.display());
}

#[test]
fn groups_the_objects_of_one_file() {
    let folder = tempfile::tempdir().unwrap();
    let universal = folder.path().join("app");
    let other = folder.path().join("helper");
    std::fs::write(&universal, "universal").unwrap();
    std::fs::write(&other, "helper").unwrap();
    let universal = universal.to_str().unwrap();
    let other = other.to_str().unwrap();

    let prepared = prepare(&[
        object(universal, DEBUG_ID),
        object(other, OTHER_DEBUG_ID),
        object(universal, OTHER_DEBUG_ID),
    ])
    .unwrap();

    let files = &prepared.files;
    let debug_ids: Vec<Vec<String>> = files
        .iter()
        .map(|file| file.debug_ids.iter().map(ToString::to_string).collect())
        .collect();
    assert_eq!(
        debug_ids,
        [vec![DEBUG_ID, OTHER_DEBUG_ID], vec![OTHER_DEBUG_ID]]
    );
    assert_eq!(files[0].size, 9);
}

#[test]
fn refuses_a_file_with_too_many_debug_ids() {
    let objects: Vec<DebugObject> = (0..=MAX_DEBUG_IDS_PER_FILE)
        .map(|index| object("app", &format!("1c877035-9424-3a67-aa37-{index:012x}")))
        .collect();

    let error = prepare(&objects).unwrap_err();

    assert!(error.to_string().contains("33 debug IDs"), "{error}");
}

#[test]
fn uploads_and_completes_a_missing_file() {
    let api = FakeApi::default()
        .answer(200, &missing())
        .answer(200, &json!({ "warnings": ["The file has no symbols."] }))
        .answer_put(200);

    let (result, output) = run(&api, &[file("target/release/app")]);

    assert_eq!(result.unwrap(), Outcome::Done);
    let posts = api.posts.borrow();
    assert_eq!(
        posts[0],
        (
            "/api/debug-files/uploads".to_owned(),
            json!({ "files": [{ "debug_ids": [DEBUG_ID], "sha256": "9f2c".repeat(16), "size": 363 }] })
        )
    );
    assert_eq!(
        *api.puts.borrow(),
        [(
            "https://storage.test/1".to_owned(),
            PathBuf::from("target/release/app"),
            363
        )]
    );
    assert_eq!(
        posts[1],
        (
            "/api/debug-files/uploads/complete".to_owned(),
            json!({ "debug_file_token": "token-1" })
        )
    );
    assert_eq!(
        output,
        format!(
            "uploaded          target/release/app  ({DEBUG_ID})\n\
             warning: The file has no symbols.\n"
        )
    );
}

#[test]
fn offers_the_compressed_copy_and_uploads_it_when_flare_asks() {
    let api = FakeApi::default()
        .answer(200, &missing_with(&json!("zstd")))
        .answer(200, &json!({ "warnings": [] }))
        .answer_put(200);

    let (result, _) = run(&api, &[compressed_file("target/release/app")]);

    assert_eq!(result.unwrap(), Outcome::Done);
    assert_eq!(
        api.posts.borrow()[0].1,
        json!({ "files": [{ "debug_ids": [DEBUG_ID], "sha256": "9f2c".repeat(16), "size": 363, "compressed_sizes": { "zstd": 80 } }] })
    );
    assert_eq!(
        *api.puts.borrow(),
        [(
            "https://storage.test/1".to_owned(),
            PathBuf::from("/tmp/upload/0.zst"),
            80
        )]
    );
}

#[test]
fn uploads_the_file_itself_when_flare_does_not_ask_for_the_compressed_copy() {
    for answer in [missing(), missing_with(&Value::Null)] {
        let api = FakeApi::default()
            .answer(200, &answer)
            .answer(200, &json!({ "warnings": [] }))
            .answer_put(200);

        let (result, _) = run(&api, &[compressed_file("target/release/app")]);

        assert!(matches!(result, Ok(Outcome::Done)), "{answer}: {result:?}");
        assert_eq!(
            *api.puts.borrow(),
            [(
                "https://storage.test/1".to_owned(),
                PathBuf::from("target/release/app"),
                363
            )],
            "{answer}"
        );
    }
}

#[test]
fn leaves_out_compressed_sizes_without_a_smaller_copy() {
    let api = FakeApi::default().answer(
        200,
        &json!({ "files": [{ "debug_ids": [DEBUG_ID], "debug_file": null }] }),
    );

    let (result, _) = run(&api, &[file("app")]);

    assert_eq!(result.unwrap(), Outcome::Done);
    let request = &api.posts.borrow()[0].1;
    assert_eq!(request["files"][0].get("compressed_sizes"), None);
}

#[test]
fn a_request_for_a_compressed_copy_that_was_not_offered_fails() {
    let api = FakeApi::default().answer(200, &missing_with(&json!("zstd")));

    let (result, _) = run(&api, &[file("app")]);

    assert_eq!(
        result.unwrap_err().to_string(),
        "Flare asked for a copy of app compressed with zstd, but the tool did not offer one"
    );
    assert!(api.puts.borrow().is_empty(), "{:?}", api.puts.borrow());
}

#[test]
fn a_request_for_an_unknown_algorithm_fails() {
    let api = FakeApi::default().answer(200, &missing_with(&json!("brotli")));

    let (result, _) = run(&api, &[compressed_file("app")]);

    assert_eq!(
        result.unwrap_err().to_string(),
        "Flare asked for a copy of app compressed with brotli, but the tool did not offer one"
    );
    assert!(api.puts.borrow().is_empty(), "{:?}", api.puts.borrow());
}

#[test]
fn skips_files_that_flare_has() {
    let api = FakeApi::default().answer(
        200,
        &json!({ "files": [{ "debug_ids": [DEBUG_ID], "debug_file": null }] }),
    );

    let (result, output) = run(&api, &[file("target/release/app")]);

    assert_eq!(result.unwrap(), Outcome::Done);
    assert!(api.puts.borrow().is_empty(), "{:?}", api.puts.borrow());
    assert_eq!(output, "already on Flare  target/release/app\n");
}

#[test]
fn describes_at_most_100_files_per_request() {
    let nothing_missing = |count: usize| json!({ "files": vec![json!({ "debug_ids": [DEBUG_ID], "debug_file": null }); count] });
    let api = FakeApi::default()
        .answer(200, &nothing_missing(100))
        .answer(200, &nothing_missing(1));
    let files = vec![file("app"); 101];

    let (result, _) = run(&api, &files);

    assert_eq!(result.unwrap(), Outcome::Done);
    let sizes: Vec<usize> = api
        .posts
        .borrow()
        .iter()
        .map(|(_, body)| body["files"].as_array().unwrap().len())
        .collect();
    assert_eq!(sizes, [100, 1]);
}

#[test]
fn a_wrong_api_key_fails() {
    let api = FakeApi::default().answer(
        403,
        &json!({ "message": "The private API key of the project is missing or not valid." }),
    );

    let (result, _) = run(&api, &[file("app")]);

    assert_eq!(
        result.unwrap_err().to_string(),
        "Flare refused the request: The private API key of the project is missing or not valid. (status 403)"
    );
}

#[test]
fn a_rejected_upload_fails() {
    let api = FakeApi::default()
        .answer(200, &missing())
        .answer(
            422,
            &json!({
                "message": "The debug file was not uploaded.",
                "errors": { "upload": ["The debug file was not uploaded."] },
            }),
        )
        .answer_put(200);

    let (result, _) = run(&api, &[file("app")]);

    assert_eq!(
        result.unwrap_err().to_string(),
        "Flare refused the request: The debug file was not uploaded. (status 422)"
    );
}

#[test]
fn a_refused_storage_upload_fails() {
    let api = FakeApi::default().answer(200, &missing()).answer_put(403);

    let (result, _) = run(&api, &[file("app")]);

    assert!(
        result.unwrap_err().to_string().contains("status 403"),
        "the storage refusal is reported"
    );
}

#[test]
fn retries_temporary_failures() {
    let api = FakeApi::default()
        .answer(503, &json!({}))
        .fail("connection reset")
        .answer(200, &missing())
        .answer(200, &json!({ "warnings": [] }))
        .answer_put(500)
        .answer_put(200);

    let (result, _) = run(&api, &[file("app")]);

    assert_eq!(result.unwrap(), Outcome::Done);
    assert_eq!(api.puts.borrow().len(), 2);
}

#[test]
fn an_unreachable_flare_does_not_fail() {
    let api = FakeApi::default()
        .answer(503, &json!({}))
        .answer(503, &json!({}))
        .answer(503, &json!({}))
        .answer(503, &json!({}));

    let (result, output) = run(&api, &[file("app")]);

    assert_eq!(result.unwrap(), Outcome::Unavailable);
    assert_eq!(api.posted_paths().len(), 4);
    assert_eq!(
        output,
        "warning: Flare cannot be reached (status 503). The debug files were not uploaded.\n"
    );
}

#[test]
fn waits_before_each_retry_and_not_after_the_last_try() {
    let api = FakeApi::default();

    retry(&api, || {
        Ok(Attempt::<()>::Temporary("status 503".to_owned(), None))
    })
    .unwrap();

    assert_eq!(*api.waits.borrow(), RETRY_DELAYS);
}

#[test]
fn waits_for_retry_after_on_a_429() {
    let api = FakeApi::default()
        .answer_retry_after(429, 30)
        .answer(200, &missing())
        .answer(200, &json!({ "warnings": [] }))
        .answer_put(200);

    let (result, _) = run(&api, &[file("app")]);

    assert_eq!(result.unwrap(), Outcome::Done);
    assert_eq!(*api.waits.borrow(), [Duration::from_secs(30)]);
}

#[test]
fn waits_for_retry_after_on_a_503() {
    let api = FakeApi::default()
        .answer_retry_after(503, 7)
        .answer(200, &missing())
        .answer(200, &json!({ "warnings": [] }))
        .answer_put(200);

    let (result, _) = run(&api, &[file("app")]);

    assert_eq!(result.unwrap(), Outcome::Done);
    assert_eq!(*api.waits.borrow(), [Duration::from_secs(7)]);
}

#[test]
fn caps_the_retry_after_wait() {
    let api = FakeApi::default()
        .answer_retry_after(429, 3600)
        .answer_retry_after(429, 3600)
        .answer_retry_after(429, 3600)
        .answer_retry_after(429, 3600);

    let (result, output) = run(&api, &[file("app")]);

    assert_eq!(result.unwrap(), Outcome::Unavailable);
    assert_eq!(*api.waits.borrow(), [MAX_RETRY_AFTER; 3]);
    assert!(output.contains("status 429"), "{output}");
}

#[test]
fn ignores_retry_after_on_other_statuses() {
    let api = FakeApi::default()
        .answer_retry_after(500, 30)
        .answer(200, &missing())
        .answer(200, &json!({ "warnings": [] }))
        .answer_put(200);

    let (result, _) = run(&api, &[file("app")]);

    assert_eq!(result.unwrap(), Outcome::Done);
    assert_eq!(*api.waits.borrow(), [RETRY_DELAYS[0]]);
}

#[test]
fn reads_retry_after_as_seconds_or_a_date() {
    let in_two_minutes = SystemTime::now() + Duration::from_secs(120);
    let date = parse_retry_after(&httpdate::fmt_http_date(in_two_minutes)).unwrap();

    assert_eq!(parse_retry_after(" 60 "), Some(Duration::from_secs(60)));
    assert!(date > Duration::from_secs(100) && date <= Duration::from_secs(120));
    assert_eq!(
        parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"),
        Some(Duration::ZERO)
    );
    assert_eq!(parse_retry_after("soon"), None);
}

#[test]
fn the_debug_output_of_the_api_hides_the_key() {
    let api = UreqApi::new("https://flareapp.io", "super-secret-key".to_owned());

    let debug = format!("{api:?}");

    assert!(!debug.contains("super-secret-key"), "{debug}");
}

#[test]
fn a_request_that_can_never_work_fails_without_retries() {
    let api = FakeApi::default().fail_for_good(ureq::Error::BadUri("flareapp.io".to_owned()));

    let (result, _) = run(&api, &[file("app")]);

    let error = result.unwrap_err();
    assert_eq!(error.to_string(), "cannot send the request to Flare");
    assert_eq!(api.posted_paths().len(), 1);
}

#[test]
fn an_unreachable_complete_does_not_fail() {
    let api = FakeApi::default()
        .answer(200, &missing())
        .fail("timed out")
        .fail("timed out")
        .fail("timed out")
        .fail("timed out")
        .answer_put(200);

    let (result, output) = run(&api, &[file("app")]);

    assert_eq!(result.unwrap(), Outcome::Unavailable);
    assert!(
        output.contains("app was uploaded, but Flare did not register it"),
        "{output}"
    );
}

/// Starts a server that answers one request with `answer` and then closes the
/// connection. Returns the URL of the server.
fn serve_once(answer: &'static [u8]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());

    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        // Read the whole request first, so the client gets the answer and not a
        // reset connection. The request body is `{}`.
        let mut request = Vec::new();
        let mut buffer = [0; 1024];
        while !request.ends_with(b"{}") {
            let read = stream.read(&mut buffer).unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
        }
        stream.write_all(answer).unwrap();
    });

    url
}

#[test]
fn an_answer_body_that_breaks_off_is_a_temporary_error() {
    let url = serve_once(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{\"files\":");
    let api = UreqApi::new(&url, "secret".to_owned());

    let error = api.post("/api/debug-files", b"{}").unwrap_err();

    assert!(is_temporary_error(&error), "{error:#}");
}
