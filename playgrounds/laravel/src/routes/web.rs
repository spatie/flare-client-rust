//! The web routes, which run with sessions, cookies and Inertia. Each route except
//! the welcome page tries one feature of the Flare client.

use laravel::prelude::*;

use crate::http::handlers::{diagnostics, welcome};

/// Registers the web routes.
pub fn routes(route: &mut Router) {
    route.get("/", welcome::show);
    route.get("/error", diagnostics::error);
    route.get("/report", diagnostics::report);
    route.get("/panic", diagnostics::panic);
    route.get("/log", diagnostics::log);

    route.fallback(async || laravel::abort(404));
}
