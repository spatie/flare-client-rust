use laravel::prelude::*;

use crate::http::handlers::{diagnostics, sessions, welcome};

pub fn routes(route: &mut Router) {
    route.get("/", welcome::show);
    route.get("/error", diagnostics::error);
    route.get("/report", diagnostics::report);
    route.get("/panic", diagnostics::panic);
    route.get("/log", diagnostics::log);
    route.get("/login/{user}", sessions::store);
    route.get("/logout", sessions::destroy);

    route.fallback(async || laravel::abort(404));
}
