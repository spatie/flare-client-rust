# Symbol uploader: plan

Status: `check`, discovery and the upload are done. Compressed uploads wait for Flare and the symbolication service. Source bundles and the release are not done. Written 2026-11-05, updated 2026-11-18.

## 1. Goal

A command-line tool that Rust users run in CI after `cargo build --release`. It finds the debug files of the build, reads their debug IDs, and uploads the files that Flare does not have yet. Flare's symbolication service then turns the raw addresses that the SDK sends into functions, files and lines.

A debug file is the file that holds the DWARF or PDB data of a binary: the binary itself, a `.dSYM` bundle, a `.debug` file or a `.pdb` file. A debug ID is the identifier that links a running binary to its debug file.

The tool lives in this workspace, because it must stay in sync with the SDK payload while both change.

## 2. Out of scope

- Flare API commands, like `list-projects`. The PHP CLI (`spatie/flare-cli`) keeps those.
- OAuth login. CI uses a token from an environment variable.
- The symbolication service and its storage. The backend plan in `flareapp.io/docs/rust-errors.md` covers them.
- The SDK payload change (`instructionAddr` on frames, a top-level `debugImages`). It is done. See "Stack frames" in `docs/design.md`.

## 3. Crate and binary

- One new crate: `crates/cargo-flareapp`, with only a binary. The tests are unit tests in the binary.
- Binary name: `cargo-flareapp`, a Cargo subcommand. Users run `cargo flareapp`, so nobody mistakes the tool for the PHP CLI, which installs a binary named `flare`. The binary also runs without Cargo, as `cargo-flareapp`.
- The SDK crates do not depend on this crate. `symbolic` is too large for every app.
- The debug ID is the contract between the SDK and this tool. Both use the string form of the `debugid` crate. A contract test checks that both read the same ID from the same binary (section 9).

## 4. Commands

### `cargo flareapp upload-debug-files [PATH]...`

`PATH` defaults to `target/release`. The command:

1. Walks the paths and opens each file with `symbolic_debuginfo::Archive`.
2. Keeps executables, dynamic libraries and debug companions (`ObjectKind::Executable`, `Library` and `Debug`). It skips object files (`.o`), `.rlib` files and files without debug information (`has_debug_info()`).
3. Removes duplicates by debug ID. Cargo puts the same binary in `target/release` and in `target/release/deps`.
4. Asks Flare which files it does not have yet (section 6).
5. Uploads only those files.
6. Prints one line per file: `uploaded` with its debug IDs, `already on Flare`, or `skipped` with the reason.

Flags:

- `--include-sources` (not built yet): also uploads a source bundle for each file (section 7). It is off by default, because a bundle holds customer source code.
- `--dry-run`: does steps 1 to 3 and prints what it would upload. It needs no API key.
- `--endpoint`: the Flare URL, `https://flareapp.io` by default. Not `FLARE_ENDPOINT`: the SDK sends to the ingress host, but the upload routes live in the Flare app, like the sourcemap upload.

The API key is the private key of the project, in `FLARE_KEY`. There is no flag for it, so it doesn't end up in the CI log.

Exit codes:

- **1**: no debug files found, no `FLARE_KEY`, a request that can't be sent (like an endpoint without `https://`), or Flare refused a request (a wrong key, an expired upload, or a file that doesn't match its description). A CI job with a wrong path or key then fails, instead of passing without an upload.
- **0 with a warning**: Flare or the storage can't be reached after 3 retries (1, 2 and 4 seconds), so an outage of Flare doesn't stop a deploy. A 5xx, 408, 429 or connection error counts as temporary. When Flare answers with status 429 or 503 and a `Retry-After` header, the tool waits as long as the header says. The tool waits 60 seconds at most.

### `cargo flareapp check <FILE>`

This command prints what Flare will see for one file: the format, the architecture, the debug ID, the code ID, and whether the file has symbols, debug information, unwind information and sources. It also prints warnings for the problems in section 5, like an ELF file without a build ID. It does not use the network.

## 5. Debug files per platform

| Platform | What the user builds | What the tool uploads |
|---|---|---|
| Linux | The binary with debug info, then `objcopy` (see below) | the `.debug` file |
| macOS | `split-debuginfo = "packed"` | the `app.dSYM` bundle |
| Windows (MSVC) | the default | the `.pdb` file next to the `.exe` |

Linux, with Sentry's commands for the same job:

```sh
objcopy --only-keep-debug target/release/app target/release/app.debug
objcopy --strip-debug --strip-unneeded target/release/app
objcopy --add-gnu-debuglink target/release/app.debug target/release/app
```

Points that the plan depends on:

- **Linux needs a build ID.** rustc does not ask the linker for a GNU build ID by default. Without one, `symbolic` makes the debug ID from a hash of the first page of `.text`. The `.debug` file that `objcopy --only-keep-debug` makes has no `.text` data, so its ID differs from the ID of the binary. Users must build with `RUSTFLAGS="-C link-arg=-Wl,--build-id"`. `check` warns when the note is missing, and `upload-debug-files` refuses the file.
- **macOS needs `packed`.** Cargo's default on macOS is `unpacked`, which leaves the DWARF data in `.o` files. The tool cannot upload those. `docs/design.md` recommends `unpacked` today for in-client resolution, so the guide must explain both modes.
- **`.dwp` files.** `split-debuginfo = "packed"` on Linux makes a `.dwp` file. `symbolic-debuginfo` 13.9.0 does not read it as a debug file, so the plan uses `objcopy` on Linux. The backend plan mentions `.dwp` and needs the same correction.
- **Symlinks.** Cargo puts the `.dSYM` bundle in `deps` and links to it from the profile folder. The tool follows symlinks.

## 6. Upload protocol

Done. The protocol is in "Uploading debug files" in `docs/rust-errors.md` of the Flare app, which replaces the first proposal here. Compressed uploads are in its section "Compressed uploads" (flareapp.io PR #3003). The code is in `crates/cargo-flareapp/src/upload.rs`.

1. `POST /api/debug-files/uploads` describes up to 100 files: the debug IDs of each file (a universal macOS binary has one per CPU type), its SHA-256 and its size. Flare answers with an `upload_token` and a signed `upload_url` for each file that it does not have yet, or `null`.
2. The tool sends each missing file with one `PUT` to its `upload_url`, with `Content-Length` and no chunked body. The URL only signs the host, so the request has no API key. The file goes straight to object storage, up to 2 GiB.
3. `POST /api/debug-files/uploads/complete` with the `debug_file_token`, one request per file. Flare checks the file and answers with `warnings`, which the tool prints.

Files go one after the other. Parts and parallel uploads can come later, if large files turn out to be a problem.

### Compressed uploads

The tool can upload a copy of each file compressed with zstd. Flare decides per file which version it wants.

- **The tool reads each file once.** It computes the SHA-256 and writes a zstd copy (level 3, with the size and a checksum in the frame) to a temporary folder at the same time. The folder is removed when the command ends.
- **The describe request offers the copy** in `compressed_sizes`, like `{"zstd": 143201554}`: the size of each copy by the name of its algorithm. The tool adds an algorithm only when its copy is smaller than the file, and leaves the field out when there is none. `size` and `sha256` stay the values of the file itself, so Flare recognizes a file that it already has, whether it was uploaded compressed or not.
- **Flare answers with `"compression": "zstd"`** in `debug_file` when it wants the copy. With `null`, or without the key, the tool uploads the file itself. An older Flare ignores `compressed_sizes` and never sends the key, so the tool works with both. Flare ignores an algorithm in the map that it doesn't accept, so a later tool can offer more algorithms without a new field.
- **An algorithm that the tool didn't offer** in the answer fails the upload with an error. The tool never uploads a version that Flare didn't ask for.
- **The symbolication service finds zstd by its magic bytes** and decompresses before it parses. Flare only asks for zstd when its setting `SYMBOLICATION_ACCEPTS_ZSTD` is on.

Why: debug files shrink 4 to 5 times. A 671 MB dSYM of rust-analyzer becomes 143 MB. Its upload over a 1.4 MB/s line took 8 minutes, and would take under 2. Reading, hashing and compressing that file takes about 2 seconds.

**Linux alternative that works today:** `objcopy --compress-debug-sections=zstd` makes a `.debug` file about 4 times smaller. binutils 2.40 supports it. With a binutils that doesn't know zstd, `=zlib` gives almost the same size. `symbolic` reads these sections itself, so Flare needs no change. Tested with the `symcache-size` tool of the symbolication service: the same SymCache as the plain file.

## 7. Source bundles

A source bundle is a zip file with the source files that one debug file refers to. Flare uses it to show code around each frame, without the SDK reading files on the server.

- The tool makes it with `SourceBundleWriter::write_object_with_filter`.
- The filter keeps only files under the workspace root. It skips the Rust standard library (`/rustc/`) and dependencies (`/registry/src/`, `/git/checkouts/`), with the same paths as `flareapp-backtrace`.
- The bundle has the same debug ID as its debug file, so Flare stores it next to that file.

## 8. Dependencies

| Crate | Use |
|---|---|
| `symbolic-debuginfo` 13.9 | read the files and make source bundles. It needs its default features: `Archive` and `Object` only exist when all format features are on. |
| `symbolic-common` 13.9 | `ByteView`, which maps a debug file into memory instead of reading all of it |
| `debugid` | the ID type, also used by the SDK |
| `clap` (derive) | arguments |
| `walkdir` | walk the paths |
| `ureq` | HTTP, with the same TLS setup as the SDK (`rustls` and the OS trust store) |
| `sha2` | the SHA-256 checksum of each file |
| `zstd` | the compressed copies, see [Compressed uploads](#compressed-uploads) |
| `tempfile` | the temporary folder for the compressed copies |
| `serde`, `serde_json` | the JSON of the requests to Flare and of its answers |
| `anyhow` | errors with context, for the messages that the tool prints |
| `flareapp-backtrace` (dev) | a test that checks that the SDK and the tool read the same debug ID |

- `symbolic` 13.9.0 needs Rust 1.83, and the workspace MSRV is 1.94, so this fits.
- Pin `symbolic` to the same major version as the backend service. Version 14 is in alpha.
- `symbolic` is MIT. `symbolicator` and `sentry-cli` are FSL-1.1-MIT, so do not copy their code.

## 9. Testing

- **Fixtures.** A small fixture crate in `crates/cargo-flareapp/tests/fixtures`. CI builds it on Linux, macOS and Windows with the settings from section 5. The repo does not hold built binaries.
- **Discovery.** Tests that check which files the walk keeps and skips, and that duplicates go away.
- **Contract.** A test that reads the debug ID of the running test binary with the SDK's reader and with this tool, and checks that both are equal. It runs on all three platforms.
- **Upload.** Tests against a local mock server for each response: nothing missing, some files missing, a part that fails once, and an invalid key.

## 10. Milestones

1. **Spike.** Done on macOS and Linux, not on Windows yet. The binary and its debug file have the same debug ID. Without a build ID, the tool refuses the ELF file. A `.dwp` file is not readable. The contract test in section 9 compares the ID with the SDK's reader.
2. **`check` and discovery.** Done.
3. **Upload.** Done, against Flare's routes on a local Flare. Not tested on a real Space yet.
4. **Source bundles.**
5. **Release.** Prebuilt binaries on GitHub releases for Linux (x86_64 and aarch64, static musl), macOS (arm64 and x86_64) and Windows (x86_64), and `cargo install cargo-flareapp`. A user guide with the Cargo profile, the `RUSTFLAGS` and the `objcopy` commands per platform.

The end-to-end test (upload, then a report from the stripped binary that Flare resolves) waits for the upload in milestone 3.

## 11. Open questions

- The token: the project key, like sourcemaps, or a separate token that can only upload.
- The upload target: presigned object-storage URLs, or chunks through the Flare API.
- The size limit and the retention for debug files and source bundles.
- Whether Flare processes reports again when their debug file arrives later. The backend plan asks this too.
- Whether the tool moves to its own repo when it grows into a general Flare CLI.

## Sources

- Cargo profiles, `split-debuginfo` and `strip`: <https://doc.rust-lang.org/cargo/reference/profiles.html>
- Sentry, Rust source context and the `objcopy` commands: <https://docs.sentry.io/platforms/rust/source-context/>
- `symbolic-debuginfo` 13.9.0: <https://docs.rs/symbolic-debuginfo/13.9.0/symbolic_debuginfo/>
- `symbolic` ELF debug ID fallback: `symbolic-debuginfo/src/elf.rs`, `ElfObject::debug_id`, tag 13.9.0
- Build IDs in Rust: <https://internals.rust-lang.org/t/emitting-build-id-when-linking-elf-binaries/15349>
