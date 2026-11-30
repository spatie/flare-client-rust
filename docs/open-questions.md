# Open questions

Questions and requests for teams outside this repo. `docs/design.md` explains the decisions that lead to them.

## Asks for the Laravel team

These are requests for Laravel for Rust. Phase 10 in section 15 of `docs/design.md` describes how `flareapp-laravel` works without them.

1. Capture the stack trace of an `Error` when a reporter is registered. Today `Error::backtrace()` returns a stack trace only when `RUST_BACKTRACE` or `RUST_LIB_BACKTRACE` is on. Without that variable, a report has one frame and no call path.
2. Give a panic the stack trace of the place that panicked. Today the stack trace of a panic starts where Laravel caught the panic, so a report of a panic has one frame.
3. Export the `Panic` error type from the `laravel` crate, with its message and its place. Today the reporter finds a panic by the name of its type, and reads the place from the text of the panic. The docs of Laravel say that this name can change.
4. Give the reporter the details of the request, or the request itself.
5. Tell the reporter when the app called `laravel::report()`. Today the reporter looks for that function on the call stack. A binary without symbols has no function names, so each report of such a binary is not handled.
6. Add a span for the dispatch of a job, like the `laravel_queueing` span of laravel-flare.
7. Make the user of a request available to packages, like the `Identify` service.
