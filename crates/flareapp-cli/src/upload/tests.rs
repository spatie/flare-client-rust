use std::cell::RefCell;
use std::collections::VecDeque;
use std::str::FromStr;

use serde_json::json;
use symbolic_debuginfo::{FileFormat, ObjectKind};

use super::*;

const DEBUG_ID: &str = "1c877035-9424-3a67-aa37-a2c7360781ed";
const OTHER_DEBUG_ID: &str = "8d6a8e1d-6b1c-3f4b-9a51-2f0c1b0e7c44";

/// Answers requests from lists of prepared answers, and remembers the requests.
#[derive(Default)]
struct FakeApi {
    answers: RefCell<VecDeque<anyhow::Result<HttpResponse>>>,
    put_answers: RefCell<VecDeque<anyhow::Result<u16>>>,
    posts: RefCell<Vec<(String, Value)>>,
    puts: RefCell<Vec<(String, PathBuf, u64)>>,
}

impl FakeApi {
    fn answer(self, status: u16, body: &Value) -> Self {
        self.answers.borrow_mut().push_back(Ok(HttpResponse {
            status,
            body: body.to_string(),
        }));
        self
    }

    /// Fails the next request, as if the network broke.
    fn fail(self, error: &str) -> Self {
        let error = ureq::Error::Io(io::Error::other(error.to_owned()));
        self.answers.borrow_mut().push_back(Err(error.into()));
        self
    }

    /// Fails the next request with an error that a retry doesn't fix.
    fn fail_for_good(self, error: ureq::Error) -> Self {
        self.answers.borrow_mut().push_back(Err(error.into()));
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
        self.answers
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

    fn scale(&self, _delay: Duration) -> Duration {
        Duration::ZERO
    }
}

fn object(path: &str, debug_id: &str) -> DebugFile {
    DebugFile {
        path: PathBuf::from(path),
        format: FileFormat::MachO,
        kind: ObjectKind::Debug,
        arch: "arm64",
        debug_id: DebugId::from_str(debug_id).unwrap(),
        code_id: None,
        has_symbols: true,
        has_debug_info: true,
        has_unwind_info: true,
        has_sources: false,
    }
}

fn file(path: &str) -> UploadFile {
    UploadFile {
        path: PathBuf::from(path),
        debug_ids: vec![DebugId::from_str(DEBUG_ID).unwrap()],
        size: 363,
        sha256: "9f2c".repeat(16),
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

    assert_eq!(
        hash(&path).unwrap(),
        (
            3,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".to_owned()
        )
    );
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

    let files = describe(&[
        object(universal, DEBUG_ID),
        object(other, OTHER_DEBUG_ID),
        object(universal, OTHER_DEBUG_ID),
    ])
    .unwrap();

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
    let objects: Vec<DebugFile> = (0..=MAX_DEBUG_IDS_PER_FILE)
        .map(|index| object("app", &format!("1c877035-9424-3a67-aa37-{index:012x}")))
        .collect();

    let error = describe(&objects).unwrap_err();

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
fn skips_files_that_flare_has() {
    let api = FakeApi::default().answer(
        200,
        &json!({ "files": [{ "debug_ids": [DEBUG_ID], "debug_file": null }] }),
    );

    let (result, output) = run(&api, &[file("target/release/app")]);

    assert_eq!(result.unwrap(), Outcome::Done);
    assert!(api.puts.borrow().is_empty());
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
        "warning: Flare can't be reached (status 503). The debug files were not uploaded.\n"
    );
}

#[test]
fn a_request_that_can_never_work_fails_without_retries() {
    let api = FakeApi::default().fail_for_good(ureq::Error::BadUri("flareapp.io".to_owned()));

    let (result, _) = run(&api, &[file("app")]);

    assert!(result.is_err());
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
        output.contains("app was uploaded, but Flare didn't register it"),
        "{output}"
    );
}
