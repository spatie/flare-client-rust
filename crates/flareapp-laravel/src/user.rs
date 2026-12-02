//! Adds the logged-in user of a web request to the reports of that request.
//!
//! The app turns on this feature with [`FlareServiceProvider::user`]. Laravel
//! only knows the user after the session starts, so the middleware of this module
//! runs in the `web` middleware group, after the session middleware of Laravel.
//!
//! [`FlareServiceProvider::user`]: crate::FlareServiceProvider::user

use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;

use laravel::auth::Authenticatable;
use laravel::http::{Middleware, Next, Request, Response};

use flareapp_core::User;

/// The future that [`FindUser::find`] returns.
type FindFuture<'a> = Pin<Box<dyn Future<Output = Option<User>> + Send + 'a>>;

/// Finds the logged-in user of a request, as the user that Flare shows.
pub(crate) trait FindUser: Send + Sync {
    /// Returns the logged-in user of `request`, or `None` for a guest. Returns
    /// `None` too when Laravel cannot load the user.
    fn find<'a>(&'a self, request: &'a Request) -> FindFuture<'a>;
}

/// Finds the user of the type `U` of the app, and turns the user into a Flare
/// user with `map`.
pub(crate) struct UserLookup<U, F> {
    map: F,
    user_type: PhantomData<fn() -> U>,
}

impl<U, F> UserLookup<U, F> {
    pub(crate) fn new(map: F) -> Self {
        Self {
            map,
            user_type: PhantomData,
        }
    }
}

impl<U, F> FindUser for UserLookup<U, F>
where
    U: Authenticatable + Send + Sync + 'static,
    F: Fn(&U) -> User + Send + Sync + 'static,
{
    fn find<'a>(&'a self, request: &'a Request) -> FindFuture<'a> {
        Box::pin(async move {
            let user = request.user::<U>().await.ok().flatten()?;

            Some((self.map)(&user))
        })
    }
}

/// A middleware of the `web` group that adds the logged-in user to the scope of
/// the request. Reports of the request then show that user.
#[derive(Clone)]
pub(crate) struct UserMiddleware(pub(crate) Arc<dyn FindUser>);

impl fmt::Debug for UserMiddleware {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserMiddleware").finish_non_exhaustive()
    }
}

impl Middleware for UserMiddleware {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        if flareapp_core::active_client().is_some()
            && let Some(user) = self.0.find(&request).await
        {
            flareapp_core::configure_scope(|scope| scope.set_user(user));
        }

        Ok(next.run(request).await)
    }
}
