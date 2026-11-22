//! The scope: the user, context, attributes, entry point, glows and log
//! breadcrumbs that every report includes.
//!
//! There is one app-wide scope, changed with [`configure_scope`]. [`with_scope`]
//! adds a scope for one piece of work on the current thread. A report merges the
//! app-wide scope with the scopes of its thread.
//!
//! User code never runs while a lock is held, so calling Flare from inside a
//! closure can't deadlock.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::mem;
use std::pin::Pin;
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::task::{Context as TaskContext, Poll};

use pin_project_lite::pin_project;
use serde_json::Value;

use flareapp_otlp::now_unix_nanos;

use crate::entry_point::EntryPoint;
use crate::level::Level;

/// The most glows a scope keeps. Older glows are dropped first.
const MAX_GLOWS: usize = 30;

/// The most log breadcrumbs a scope keeps, the same as the PHP client.
const MAX_BREADCRUMBS: usize = 100;

static GLOBAL: RwLock<Scope> = RwLock::new(Scope::empty());

thread_local! {
    /// The scopes that [`with_scope`] and [`WithScope`] pushed on this thread,
    /// innermost last.
    static SCOPE_STACK: RefCell<Vec<Scope>> = const { RefCell::new(Vec::new()) };
}

/// The user that was logged in when an error happened.
///
/// Flare uses `id` to count affected users, and shows `email` or `name` as the
/// label.
#[derive(Debug, Clone, PartialEq)]
#[must_use]
pub struct User {
    pub(crate) id: String,
    pub(crate) email: Option<String>,
    pub(crate) name: Option<String>,
    pub(crate) attributes: BTreeMap<String, Value>,
}

impl User {
    /// Creates a user with the id from your application.
    pub fn new<S: Into<String>>(id: S) -> Self {
        Self {
            id: id.into(),
            email: None,
            name: None,
            attributes: BTreeMap::new(),
        }
    }

    /// Sets the email address.
    pub fn email<S: Into<String>>(mut self, email: S) -> Self {
        self.email = Some(email.into());

        self
    }

    /// Sets the full name.
    pub fn name<S: Into<String>>(mut self, name: S) -> Self {
        self.name = Some(name.into());

        self
    }

    /// Adds an extra detail about the user, like their plan.
    pub fn attribute<K: Into<String>, V: Into<Value>>(mut self, key: K, value: V) -> Self {
        self.attributes.insert(key.into(), value.into());

        self
    }
}

/// A breadcrumb that you add with [`glow`], shown on the timeline of a report.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Glow {
    pub(crate) name: String,
    pub(crate) level: Level,
    pub(crate) context: Value,
    /// When the glow was added, in nanoseconds since the Unix epoch.
    pub(crate) time_unix_nano: u64,
}

/// A log line that the logging integrations recorded, shown on the timeline of a
/// report.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Breadcrumb {
    pub(crate) message: String,
    pub(crate) level: Level,
    pub(crate) context: BTreeMap<String, Value>,
    /// When the log line was written, in nanoseconds since the Unix epoch.
    pub(crate) time_unix_nano: u64,
}

/// The user, context, attributes, entry point, glows and log breadcrumbs that
/// reports include.
///
/// Change it with [`configure_scope`], [`with_scope`] or
/// [`ScopeFutureExt::with_flare_scope`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Scope {
    pub(crate) user: Option<User>,
    pub(crate) context: BTreeMap<String, Value>,
    pub(crate) glows: VecDeque<Glow>,
    pub(crate) breadcrumbs: VecDeque<Breadcrumb>,
    pub(crate) attributes: BTreeMap<String, Value>,
    pub(crate) entry_point: Option<EntryPoint>,
}

impl Scope {
    const fn empty() -> Self {
        Self {
            user: None,
            context: BTreeMap::new(),
            glows: VecDeque::new(),
            breadcrumbs: VecDeque::new(),
            attributes: BTreeMap::new(),
            entry_point: None,
        }
    }

    /// Sets the user that reports belong to.
    pub fn set_user(&mut self, user: User) {
        self.user = Some(user);
    }

    /// Removes the user, for example after a logout.
    pub fn remove_user(&mut self) {
        self.user = None;
    }

    /// Adds a piece of context, shown under "custom context" in Flare.
    ///
    /// ```
    /// flareapp_core::configure_scope(|scope| {
    ///     scope.set_context("order", serde_json::json!({ "id": 7 }));
    /// });
    /// ```
    pub fn set_context<K: Into<String>, V: Into<Value>>(&mut self, key: K, value: V) {
        self.context.insert(key.into(), value.into());
    }

    /// Removes a piece of context.
    pub fn remove_context(&mut self, key: &str) {
        self.context.remove(key);
    }

    /// Sets an attribute that reports include as it is, like `http.request.method`.
    /// Integrations use this for request data.
    pub fn set_attribute<K: Into<String>, V: Into<Value>>(&mut self, key: K, value: V) {
        self.attributes.insert(key.into(), value.into());
    }

    /// Sets what started the current work: a web request, a command or a job.
    ///
    /// Inside [`with_scope`] or [`ScopeFutureExt::with_flare_scope`], it wins over
    /// the entry point of any `tracing` span. In the app-wide scope, it comes
    /// after the spans, so a job span still names its own job. Without an entry
    /// point anywhere, Flare uses the command line of the process.
    pub fn set_entry_point(&mut self, entry_point: EntryPoint) {
        self.entry_point = Some(entry_point);
    }

    fn add_breadcrumb(&mut self, breadcrumb: Breadcrumb) {
        if self.breadcrumbs.len() >= MAX_BREADCRUMBS {
            self.breadcrumbs.pop_front();
        }
        self.breadcrumbs.push_back(breadcrumb);
    }

    fn add_glow(&mut self, glow: Glow) {
        if self.glows.len() >= MAX_GLOWS {
            self.glows.pop_front();
        }
        self.glows.push_back(glow);
    }

    /// Copies the fields that [`configure_scope`] can change. The copy has no
    /// glows and breadcrumbs, because `configure_scope` does not change them.
    fn settings(&self) -> Self {
        Self {
            user: self.user.clone(),
            context: self.context.clone(),
            attributes: self.attributes.clone(),
            entry_point: self.entry_point.clone(),
            ..Self::empty()
        }
    }

    /// Applies the changes between `before` and `after` to this scope. Fields and
    /// keys that did not change keep their current value, so changes that other
    /// code made in the meantime are kept.
    fn apply_changes(&mut self, before: &Self, after: Self) {
        if after.user != before.user {
            self.user = after.user;
        }
        apply_map_changes(&mut self.context, &before.context, after.context);
        apply_map_changes(&mut self.attributes, &before.attributes, after.attributes);
        if after.entry_point != before.entry_point {
            self.entry_point = after.entry_point;
        }
    }

    /// Puts `top` on top of this scope. Values in `top` win.
    fn merge(&mut self, top: &Scope) {
        if let Some(user) = &top.user {
            self.user = Some(user.clone());
        }
        self.context.extend(top.context.clone());
        for glow in &top.glows {
            self.add_glow(glow.clone());
        }
        for breadcrumb in &top.breadcrumbs {
            self.add_breadcrumb(breadcrumb.clone());
        }
        self.attributes.extend(top.attributes.clone());
        if let Some(entry_point) = &top.entry_point {
            self.entry_point = Some(entry_point.clone());
        }
    }
}

/// Changes the current scope.
///
/// Outside [`with_scope`], this changes the app-wide scope. Inside `with_scope`,
/// it changes the scope of that piece of work.
///
/// Two calls that change the app-wide scope at the same time keep each other's
/// changes. When both calls change the same field or key, the call that ends last
/// wins.
///
/// ```
/// use flareapp_core::User;
///
/// flareapp_core::configure_scope(|scope| scope.set_user(User::new("42")));
/// ```
pub fn configure_scope<F: FnOnce(&mut Scope)>(configure: F) {
    let innermost = with_scope_stack(|stack| stack.last_mut().map(mem::take)).flatten();

    match innermost {
        Some(scope) => configure_nested_scope(scope, configure),
        None => configure_app_scope(configure),
    }
}

/// Runs `configure` on `innermost`, the innermost nested scope that
/// [`configure_scope`] took out of the stack, and puts the scope back.
///
/// The stack is not borrowed while `configure` runs, so `configure` can call
/// Flare. What that code adds to the scope in the meantime, like a glow or a
/// nested `configure_scope` call, is kept.
fn configure_nested_scope<F: FnOnce(&mut Scope)>(mut innermost: Scope, configure: F) {
    configure(&mut innermost);
    with_scope_stack(|stack| {
        if let Some(slot) = stack.last_mut() {
            let added_meanwhile = mem::replace(slot, innermost);
            slot.merge(&added_meanwhile);
        }
    });
}

/// Runs `configure` on a copy of the settings of the app-wide scope, and then
/// applies the changes to the app-wide scope.
///
/// No lock is held while `configure` runs, so `configure` can call Flare. Changes
/// that other code makes in the meantime, also on other threads, are kept.
fn configure_app_scope<F: FnOnce(&mut Scope)>(configure: F) {
    let before = read_app_scope().settings();
    let mut after = before.clone();
    configure(&mut after);
    write_app_scope().apply_changes(&before, after);
}

/// Applies the changes between `before` and `after` to `target`. Removes the keys
/// that `after` no longer has, and sets the keys that are new or changed.
fn apply_map_changes(
    target: &mut BTreeMap<String, Value>,
    before: &BTreeMap<String, Value>,
    after: BTreeMap<String, Value>,
) {
    for key in before.keys().filter(|key| !after.contains_key(*key)) {
        target.remove(key);
    }
    for (key, value) in after {
        if before.get(&key) != Some(&value) {
            target.insert(key, value);
        }
    }
}

/// Runs `work` with an extra scope on the current thread, and removes that scope
/// afterwards, also when `work` panics.
///
/// ```
/// use flareapp_core::User;
///
/// let total = flareapp_core::with_scope(
///     |scope| scope.set_user(User::new("42")),
///     || 1 + 1,
/// );
/// ```
pub fn with_scope<C, W, R>(configure: C, work: W) -> R
where
    C: FnOnce(&mut Scope),
    W: FnOnce() -> R,
{
    let mut scope = Scope::default();
    configure(&mut scope);
    with_scope_stack(|stack| stack.push(scope));

    let _pop = PopScopeOnDrop;

    work()
}

/// Adds a glow: a breadcrumb that shows up on the timeline of the next reports.
///
/// ```
/// use flareapp_core::Level;
///
/// flareapp_core::glow("cart updated", Level::Info, serde_json::json!({ "items": 3 }));
/// ```
pub fn glow<N: Into<String>, C: Into<Value>>(name: N, level: Level, context: C) {
    let glow = Glow {
        name: name.into(),
        level,
        context: context.into(),
        time_unix_nano: now_unix_nanos(),
    };

    add_to_current_scope(|scope| scope.add_glow(glow));
}

/// Records a log line as a breadcrumb in the current scope. The logging
/// integrations call this; error reports then show the line on their timeline.
pub fn add_log_breadcrumb<M: Into<String>>(
    message: M,
    level: Level,
    context: BTreeMap<String, Value>,
) {
    let breadcrumb = Breadcrumb {
        message: message.into(),
        level,
        context,
        time_unix_nano: now_unix_nanos(),
    };

    add_to_current_scope(|scope| scope.add_breadcrumb(breadcrumb));
}

/// Adds to the innermost scope of this thread, or to the app-wide scope when
/// there is none.
fn add_to_current_scope<F: FnOnce(&mut Scope)>(add: F) {
    // `add` moves into the thread-local closure, so it is kept in an `Option` to
    // run it on the app-wide scope when the stack is empty.
    let mut add = Some(add);
    with_scope_stack(|stack| {
        if let Some(scope) = stack.last_mut()
            && let Some(add) = add.take()
        {
            add(scope);
        }
    });

    if let Some(add) = add {
        add(&mut write_app_scope());
    }
}

pin_project! {
    /// A future that runs with its own scope. Create it with
    /// [`ScopeFutureExt::with_flare_scope`].
    #[derive(Debug)]
    #[must_use = "futures do nothing unless you `.await` or poll them"]
    pub struct WithScope<F> {
        #[pin]
        future: F,
        scope: Option<Scope>,
    }
}

impl<F: Future> Future for WithScope<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, context: &mut TaskContext<'_>) -> Poll<F::Output> {
        let this = self.project();

        // An async task can run on another thread after every `.await`, so the
        // scope is put on the current thread for each poll, and taken back after.
        with_scope_stack(|stack| stack.push(this.scope.take().unwrap_or_default()));
        let _restore = RestoreScopeOnDrop { scope: this.scope };

        this.future.poll(context)
    }
}

/// Takes the future's scope back from the thread, also when the poll panics.
struct RestoreScopeOnDrop<'a> {
    scope: &'a mut Option<Scope>,
}

impl Drop for RestoreScopeOnDrop<'_> {
    fn drop(&mut self) {
        *self.scope = with_scope_stack(Vec::pop).flatten();
    }
}

/// Gives a future its own scope, so the user, context and breadcrumbs of one
/// request stay with that request, across every `.await`.
///
/// ```
/// use flareapp_core::{Scope, ScopeFutureExt, User};
///
/// let mut scope = Scope::default();
/// scope.set_user(User::new("42"));
/// let request = async { /* handle the request */ }.with_flare_scope(scope);
/// ```
pub trait ScopeFutureExt: Future + Sized {
    /// Runs this future with `scope` on top of the app-wide scope.
    fn with_flare_scope(self, scope: Scope) -> WithScope<Self> {
        WithScope {
            future: self,
            scope: Some(scope),
        }
    }
}

impl<F: Future> ScopeFutureExt for F {}

/// Returns the scope a report on this thread gets: the app-wide scope with the
/// scopes of this thread on top.
pub(crate) fn current_scope() -> Scope {
    let mut scope = read_app_scope().clone();
    with_scope_stack(|stack| {
        for nested in stack.iter() {
            scope.merge(nested);
        }
    });

    scope
}

/// The entry points of the scopes of the current thread, kept apart because
/// `tracing` spans rank between them.
#[derive(Debug, Default)]
pub(crate) struct ScopeEntryPoints {
    /// The entry point of the innermost nested scope that has one.
    pub(crate) nested: Option<EntryPoint>,
    /// The entry point of the app-wide scope. It is only read when `nested` is
    /// `None`, because `nested` wins.
    pub(crate) global: Option<EntryPoint>,
}

/// Returns the entry points of the nested scopes and the app-wide scope.
///
/// This clones only the entry points, not the whole scope like [`current_scope`],
/// so it is cheap enough for every log line.
pub(crate) fn scope_entry_points() -> ScopeEntryPoints {
    let nested = with_scope_stack(|stack| {
        stack
            .iter()
            .rev()
            .find_map(|scope| scope.entry_point.clone())
    })
    .flatten();

    let global = if nested.is_none() {
        read_app_scope().entry_point.clone()
    } else {
        None
    };

    ScopeEntryPoints { nested, global }
}

/// Returns whether a nested scope has an entry point, without cloning it.
///
/// When it does, that entry point wins over everything but another nested scope,
/// so callers can skip looking for the entry point of a `tracing` span.
///
/// Used by the Flare integrations. Not part of the public API.
#[doc(hidden)]
pub fn has_nested_entry_point() -> bool {
    with_scope_stack(|stack| stack.iter().any(|scope| scope.entry_point.is_some())).unwrap_or(false)
}

/// Returns the entry point of the innermost nested scope that has one.
///
/// The `tracing` layer reads it while a root span runs, because the scope is gone
/// when the span closes.
///
/// Used by the Flare integrations. Not part of the public API.
#[doc(hidden)]
pub fn nested_entry_point() -> Option<EntryPoint> {
    with_scope_stack(|stack| {
        stack
            .iter()
            .rev()
            .find_map(|scope| scope.entry_point.clone())
    })
    .flatten()
}

/// Sets the entry point of the app-wide scope, for tests.
#[cfg(any(test, feature = "testing"))]
pub(crate) fn set_global_entry_point(entry_point: Option<EntryPoint>) {
    write_app_scope().entry_point = entry_point;
}

/// Locks the app-wide scope for reading.
///
/// A panic in another thread poisons the lock. The scope inside stays valid, so
/// Flare keeps using it.
fn read_app_scope() -> RwLockReadGuard<'static, Scope> {
    GLOBAL.read().unwrap_or_else(PoisonError::into_inner)
}

/// Locks the app-wide scope for writing. A poisoned lock is fine here, for the
/// same reason as in [`read_app_scope`].
fn write_app_scope() -> RwLockWriteGuard<'static, Scope> {
    GLOBAL.write().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `f` with the scope stack of this thread. Returns `None` when the thread is
/// shutting down and its scopes are already gone, or when the stack is already
/// borrowed.
fn with_scope_stack<R, F: FnOnce(&mut Vec<Scope>) -> R>(f: F) -> Option<R> {
    SCOPE_STACK
        .try_with(|stack| stack.try_borrow_mut().ok().map(|mut stack| f(&mut stack)))
        .ok()
        .flatten()
}

/// Removes the innermost scope of this thread when it goes out of scope.
struct PopScopeOnDrop;

impl Drop for PopScopeOnDrop {
    fn drop(&mut self) {
        with_scope_stack(Vec::pop);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn glow_names(scope: &Scope) -> Vec<&str> {
        scope.glows.iter().map(|glow| glow.name.as_str()).collect()
    }

    #[test]
    fn keeps_the_last_thirty_glows() {
        let mut scope = Scope::default();

        for index in 0..35 {
            scope.add_glow(Glow {
                name: index.to_string(),
                level: Level::Info,
                context: Value::Null,
                time_unix_nano: 0,
            });
        }

        assert_eq!(scope.glows.len(), 30);
        assert_eq!(
            scope.glows.front().map(|glow| glow.name.as_str()),
            Some("5")
        );
    }

    #[test]
    fn keeps_the_last_hundred_breadcrumbs() {
        let mut scope = Scope::default();

        for index in 0..105 {
            scope.add_breadcrumb(Breadcrumb {
                message: index.to_string(),
                level: Level::Info,
                context: BTreeMap::new(),
                time_unix_nano: 0,
            });
        }

        assert_eq!(scope.breadcrumbs.len(), 100);
        assert_eq!(
            scope
                .breadcrumbs
                .front()
                .map(|breadcrumb| breadcrumb.message.as_str()),
            Some("5")
        );
    }

    #[test]
    fn with_scope_adds_a_scope_for_the_work_only() {
        let inside = with_scope(
            |scope| {
                scope.set_user(User::new("42"));
                scope.set_context("order", json!({ "id": 7 }));
            },
            current_scope,
        );

        assert_eq!(
            inside.user.as_ref().map(|user| user.id.as_str()),
            Some("42")
        );
        assert_eq!(inside.context.get("order"), Some(&json!({ "id": 7 })));
        assert!(!current_scope().context.contains_key("order"));
    }

    #[test]
    fn configure_scope_inside_with_scope_changes_that_scope() {
        let inside = with_scope(
            |_| {},
            || {
                configure_scope(|scope| scope.set_context("step", "checkout"));
                glow("paid", Level::Info, Value::Null);
                current_scope()
            },
        );

        assert_eq!(inside.context.get("step"), Some(&json!("checkout")));
        assert_eq!(glow_names(&inside), ["paid"]);
        assert!(!current_scope().context.contains_key("step"));
    }

    #[test]
    fn the_scope_is_removed_when_the_work_panics() {
        let result = std::panic::catch_unwind(|| {
            with_scope(|scope| scope.set_context("doomed", true), || panic!("boom"));
        });

        assert!(result.is_err());
        assert!(!current_scope().context.contains_key("doomed"));
    }

    /// A future that is pending once, so it is polled twice.
    struct YieldOnce(bool);

    impl Future for YieldOnce {
        type Output = ();

        fn poll(mut self: Pin<&mut Self>, context: &mut TaskContext<'_>) -> Poll<()> {
            if self.0 {
                Poll::Ready(())
            } else {
                self.0 = true;
                context.waker().wake_by_ref();
                Poll::Pending
            }
        }
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let mut context = TaskContext::from_waker(std::task::Waker::noop());

        loop {
            if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
                return output;
            }
        }
    }

    #[test]
    fn a_future_keeps_its_scope_across_awaits() {
        let mut scope = Scope::default();
        scope.set_user(User::new("42"));

        let (before, after) = block_on(
            async {
                configure_scope(|scope| scope.set_context("step", "checkout"));
                let before = current_scope();
                YieldOnce(false).await;
                (before, current_scope())
            }
            .with_flare_scope(scope),
        );

        assert_eq!(
            before.user.as_ref().map(|user| user.id.as_str()),
            Some("42")
        );
        assert_eq!(after.user.as_ref().map(|user| user.id.as_str()), Some("42"));
        assert_eq!(after.context.get("step"), Some(&json!("checkout")));
        assert!(!current_scope().context.contains_key("step"));
    }

    #[test]
    fn glows_added_inside_configure_scope_are_kept() {
        let inside = with_scope(
            |_| {},
            || {
                glow("before", Level::Debug, Value::Null);
                configure_scope(|scope| {
                    glow("nested", Level::Debug, Value::Null);
                    scope.set_context("nested", true);
                });
                current_scope()
            },
        );

        assert_eq!(glow_names(&inside), ["before", "nested"]);
    }

    #[test]
    fn an_entry_point_set_in_a_nested_configure_scope_is_kept() {
        let entry_point = EntryPoint::queue("send-invoice");

        let nested = with_scope(
            |_| {},
            || {
                configure_scope(|_| {
                    configure_scope(|scope| scope.set_entry_point(entry_point.clone()));
                });
                scope_entry_points().nested
            },
        );

        assert_eq!(nested, Some(entry_point));
    }

    #[test]
    fn a_nested_scope_entry_point_is_found_without_cloning() {
        assert!(!has_nested_entry_point());

        let inside = with_scope(
            |scope| scope.set_entry_point(EntryPoint::queue("send-invoice")),
            has_nested_entry_point,
        );

        assert!(inside);
    }

    #[test]
    fn the_innermost_entry_point_wins() {
        let outer = EntryPoint::queue("send-invoice");
        let inner = EntryPoint::web("https://shop.test/users/7");

        let (between, inside) = with_scope(
            |scope| scope.set_entry_point(outer.clone()),
            || {
                let between = with_scope(|_| {}, || scope_entry_points().nested);
                let inside = with_scope(
                    |scope| scope.set_entry_point(inner.clone()),
                    || scope_entry_points().nested,
                );
                (between, inside)
            },
        );

        assert_eq!(between, Some(outer));
        assert_eq!(inside, Some(inner));
    }

    #[test]
    fn applying_changes_keeps_the_glows() {
        let mut scope = Scope::default();
        scope.add_glow(Glow {
            name: "added meanwhile".to_owned(),
            level: Level::Info,
            context: Value::Null,
            time_unix_nano: 0,
        });
        let mut after = Scope::default();
        after.set_user(User::new("42"));

        scope.apply_changes(&Scope::default(), after);

        assert_eq!(glow_names(&scope), ["added meanwhile"]);
    }

    #[test]
    fn applying_changes_takes_the_new_user() {
        let mut scope = Scope::default();
        let mut after = Scope::default();
        after.set_user(User::new("42"));

        scope.apply_changes(&Scope::default(), after);

        assert_eq!(scope.user.as_ref().map(|user| user.id.as_str()), Some("42"));
    }

    #[test]
    fn applying_changes_keeps_context_that_was_added_meanwhile() {
        let mut scope = Scope::default();
        scope.set_context("added meanwhile", true);
        let mut after = Scope::default();
        after.set_context("step", "checkout");

        scope.apply_changes(&Scope::default(), after);

        assert_eq!(
            scope.context.keys().collect::<Vec<_>>(),
            ["added meanwhile", "step"]
        );
    }

    #[test]
    fn applying_changes_removes_context_that_was_removed() {
        let mut before = Scope::default();
        before.set_context("step", "checkout");
        let mut scope = before.clone();

        scope.apply_changes(&before, Scope::default());

        assert!(scope.context.is_empty());
    }

    #[test]
    fn a_nested_configure_scope_keeps_its_change_in_the_app_wide_scope() {
        let _serial = crate::test_support::serial();
        let _reset = crate::test_support::GlobalEntryPoint;

        configure_scope(|_| {
            configure_scope(|scope| scope.set_entry_point(EntryPoint::queue("send-invoice")));
        });

        assert_eq!(
            scope_entry_points().global,
            Some(EntryPoint::queue("send-invoice"))
        );
    }
}
