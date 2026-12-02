//! The scope: the user, context, attributes, entry point, glows, log breadcrumbs
//! and database queries that every report includes.
//!
//! There is one app-wide scope, changed with [`configure_scope`]. [`with_scope`]
//! adds a scope for one piece of work on the current thread. A report merges the
//! app-wide scope with the scopes of its thread.
//!
//! Some Flare integrations keep a scope for each piece of work of a framework,
//! like each request or job of Laravel for Rust. Inside such a piece of work,
//! [`configure_scope`], glows and log breadcrumbs go to the scope of that piece
//! of work, and not to the app-wide scope. A report then merges the app-wide
//! scope, the scope of the piece of work and the scopes of its thread.
//!
//! The Flare client never holds a lock while your code runs. So a closure that
//! you pass to these functions can call the Flare client without a deadlock.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{OnceLock, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use pin_project_lite::pin_project;
use serde_json::Value;

use flareapp_otlp::{KeyValue, now_unix_nanos};

use crate::entry_point::EntryPoint;
use crate::level::Level;

/// The most glows a scope keeps. Older glows are dropped first.
const MAX_GLOWS: usize = 30;

/// The most log breadcrumbs a scope keeps, the same as the PHP client.
const MAX_BREADCRUMBS: usize = 100;

/// The most database queries a scope keeps, the same as the PHP client. Older
/// queries are dropped first.
const MAX_QUERIES: usize = 100;

/// The app-wide scope. [`configure_scope`] changes this scope outside a nested
/// scope and outside a piece of work of a [`ScopeSource`]. Every report on every
/// thread gets the app-wide scope.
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
    /// The fields of the log line. The encoder turns them into the JSON context of
    /// the breadcrumb. That work runs on the worker thread, not on the app thread.
    pub(crate) fields: Vec<KeyValue>,
    /// When the log line was written, in nanoseconds since the Unix epoch.
    pub(crate) time_unix_nano: u64,
}

/// A database query that an integration recorded with [`add_query`], shown on
/// the timeline of a report.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Query {
    /// The SQL of the query, with placeholders instead of values.
    pub(crate) sql: String,
    /// The other details of the query, like the name of the connection.
    pub(crate) attributes: Vec<KeyValue>,
    /// When the query started, in nanoseconds since the Unix epoch.
    pub(crate) start_time_unix_nano: u64,
    /// When the query ended, in nanoseconds since the Unix epoch.
    pub(crate) end_time_unix_nano: u64,
}

/// The user, context, attributes, entry point, glows, log breadcrumbs and
/// database queries that reports include.
///
/// Change it with [`configure_scope`], [`with_scope`] or
/// [`ScopeFutureExt::with_flare_scope`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Scope {
    pub(crate) user: Option<User>,
    pub(crate) context: BTreeMap<String, Value>,
    pub(crate) glows: VecDeque<Glow>,
    pub(crate) breadcrumbs: VecDeque<Breadcrumb>,
    pub(crate) queries: VecDeque<Query>,
    pub(crate) attributes: BTreeMap<String, Value>,
    pub(crate) entry_point: Option<EntryPoint>,
}

impl Scope {
    /// Creates an empty scope, the same as `Scope::default()`. This function is
    /// `const`, so the [`GLOBAL`] static can use it.
    const fn empty() -> Self {
        Self {
            user: None,
            context: BTreeMap::new(),
            glows: VecDeque::new(),
            breadcrumbs: VecDeque::new(),
            queries: VecDeque::new(),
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
    /// # Examples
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
    /// Inside [`with_scope`] or [`ScopeFutureExt::with_flare_scope`], this entry
    /// point wins over the entry point of any `tracing` span. In the app-wide
    /// scope, this entry point comes after the spans, so a job span still names
    /// its own job. Without an entry point anywhere, the Flare client uses the
    /// command line of the process. The docs of [`EntryPoint`] explain the order.
    pub fn set_entry_point(&mut self, entry_point: EntryPoint) {
        self.entry_point = Some(entry_point);
    }

    fn add_breadcrumb(&mut self, breadcrumb: Breadcrumb) {
        push_bounded(&mut self.breadcrumbs, breadcrumb, MAX_BREADCRUMBS);
    }

    fn add_glow(&mut self, glow: Glow) {
        push_bounded(&mut self.glows, glow, MAX_GLOWS);
    }

    fn add_query(&mut self, query: Query) {
        push_bounded(&mut self.queries, query, MAX_QUERIES);
    }

    /// Copies the fields that [`configure_scope`] can change. The copy has no
    /// glows, breadcrumbs and queries, because `configure_scope` does not change
    /// them.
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
        self.context.extend(clone_entries(&top.context));
        for glow in &top.glows {
            self.add_glow(glow.clone());
        }
        for breadcrumb in &top.breadcrumbs {
            self.add_breadcrumb(breadcrumb.clone());
        }
        for query in &top.queries {
            self.add_query(query.clone());
        }
        self.attributes.extend(clone_entries(&top.attributes));
        if let Some(entry_point) = &top.entry_point {
            self.entry_point = Some(entry_point.clone());
        }
    }
}

/// Adds `item` to the end of `items`. Drops the oldest item first when `items`
/// already has `max` items.
fn push_bounded<T>(items: &mut VecDeque<T>, item: T, max: usize) {
    if items.len() >= max {
        items.pop_front();
    }
    items.push_back(item);
}

/// Returns a copy of each entry of `map`, without a copy of the whole map.
fn clone_entries(map: &BTreeMap<String, Value>) -> impl Iterator<Item = (String, Value)> {
    map.iter().map(|(key, value)| (key.clone(), value.clone()))
}

/// Changes the current scope.
///
/// Inside [`with_scope`], this function changes the scope of that piece of work.
/// Inside a request or a job of a framework that keeps a scope for each piece of
/// work, like Laravel for Rust, this function changes the scope of that request
/// or job. Everywhere else, this function changes the app-wide scope.
///
/// Two calls that change the app-wide scope at the same time keep the changes of
/// both calls. When both calls change the same field or key, the call that ends
/// last wins.
///
/// # Examples
///
/// ```
/// use flareapp_core::User;
///
/// flareapp_core::configure_scope(|scope| scope.set_user(User::new("42")));
/// ```
pub fn configure_scope<F: FnOnce(&mut Scope)>(configure: F) {
    if let Some(before) = with_scope_stack(|stack| stack.last().map(Scope::settings)).flatten() {
        configure_nested_scope(&before, configure);
    } else if let Some(before) = work_scope_settings() {
        configure_work_scope(&before, configure);
    } else {
        configure_app_scope(configure);
    }
}

/// The functions of the integration that keeps a scope for each piece of work,
/// like each request, job or command of a framework. See [`set_scope_source`].
///
/// A framework like Laravel for Rust runs each request without a [`with_scope`]
/// call around the request. Without a scope source, the breadcrumbs, the glows
/// and the user of every request then land in the app-wide scope, and every
/// report gets the data of other requests.
///
/// The Flare integrations use this type. This type is not part of the public API.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct ScopeSource {
    /// Runs `change` on the scope of the innermost piece of work that runs now.
    /// Does not run `change` when no piece of work runs now. The change then goes
    /// to the app-wide scope.
    pub change: fn(&mut ChangeScope<'_>),
    /// Runs `read` on the scope of each piece of work that runs now, the outermost
    /// piece of work first.
    pub read: fn(&mut ReadScope<'_>),
}

/// The change that [`ScopeSource::change`] runs on the scope of a piece of work.
#[doc(hidden)]
pub type ChangeScope<'a> = dyn FnMut(&mut Scope) + 'a;

/// The function that [`ScopeSource::read`] runs on the scope of each piece of
/// work.
#[doc(hidden)]
pub type ReadScope<'a> = dyn FnMut(&Scope) + 'a;

/// The scope source, when an integration set one.
static SCOPE_SOURCE: OnceLock<ScopeSource> = OnceLock::new();

/// Sets the integration that keeps a scope for each piece of work. Only the first
/// call has an effect.
///
/// With a scope source, breadcrumbs, glows and [`configure_scope`] go to the scope
/// of the current piece of work, unless a [`with_scope`] call runs on the thread.
/// A report gets the app-wide scope, then the scopes of the source, then the
/// scopes of the thread.
///
/// The Flare integrations use this function. This function is not part of the
/// public API.
#[doc(hidden)]
pub fn set_scope_source(source: ScopeSource) {
    let _ = SCOPE_SOURCE.set(source);
}

/// Runs `change` on the scope of the current piece of work. Returns `change`
/// again when no scope source is set, or when no piece of work runs now.
fn change_work_scope<F: FnOnce(&mut Scope)>(change: F) -> Option<F> {
    let Some(source) = SCOPE_SOURCE.get() else {
        return Some(change);
    };

    let mut change = Some(change);
    (source.change)(&mut |scope| {
        if let Some(change) = change.take() {
            change(scope);
        }
    });

    change
}

/// Returns the settings of the scope of the current piece of work, or `None`
/// when no piece of work runs now.
fn work_scope_settings() -> Option<Scope> {
    let mut settings = None;
    let _ = change_work_scope(|scope| settings = Some(scope.settings()));

    settings
}

/// Runs `configure` on a copy of `before`, the settings of the scope of the
/// current piece of work. Then the function applies the changes to that scope.
/// No lock is held while `configure` runs, as in [`configure_nested_scope`].
fn configure_work_scope<F: FnOnce(&mut Scope)>(before: &Scope, configure: F) {
    let mut after = before.clone();
    configure(&mut after);
    let _ = change_work_scope(|scope| scope.apply_changes(before, after));
}

/// Runs `configure` on a copy of `before`, the settings of the innermost nested
/// scope. Then the function applies the changes to that scope.
///
/// The scope stays on the stack while `configure` runs, and the code does not
/// borrow the stack. So `configure` can call the Flare client, and a report
/// that `configure` sends has the whole scope. The scope keeps the changes that
/// other code makes in the meantime, like a glow or a nested `configure_scope`
/// call. When `configure` panics, the scope keeps its data.
fn configure_nested_scope<F: FnOnce(&mut Scope)>(before: &Scope, configure: F) {
    let mut after = before.clone();
    configure(&mut after);
    with_scope_stack(|stack| {
        if let Some(innermost) = stack.last_mut() {
            innermost.apply_changes(before, after);
        }
    });
}

/// Runs `configure` on a copy of the settings of the app-wide scope, and then
/// applies the changes to the app-wide scope.
///
/// No lock is held while `configure` runs, so `configure` can call the Flare
/// client. Changes that other code makes in the meantime, also on other threads,
/// are kept.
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
/// # Examples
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
/// # Examples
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
/// integrations call this function. Error reports then show the line on their
/// timeline, with `fields` as the context of the line.
pub fn add_log_breadcrumb<M: Into<String>>(message: M, level: Level, fields: Vec<KeyValue>) {
    let breadcrumb = Breadcrumb {
        message: message.into(),
        level,
        fields,
        time_unix_nano: now_unix_nanos(),
    };

    add_to_current_scope(|scope| scope.add_breadcrumb(breadcrumb));
}

/// Records a database query in the current scope. The database integrations call
/// this function right after a query ends. Error reports then show the query on
/// their timeline, like the PHP client of Flare does.
///
/// Flare shows `sql` without changes. So `sql` must have placeholders instead of
/// values, like `select * from users where id = ?`. `duration` is the time that
/// the query took. The query ends when this function runs. `attributes` are the
/// other details of the query, like `code.file.path`. A scope keeps the last 100
/// queries.
pub fn add_query<S: Into<String>>(sql: S, duration: Duration, attributes: Vec<KeyValue>) {
    let end_time_unix_nano = now_unix_nanos();
    let duration = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
    let query = Query {
        sql: sql.into(),
        attributes,
        start_time_unix_nano: end_time_unix_nano.saturating_sub(duration),
        end_time_unix_nano,
    };

    add_to_current_scope(|scope| scope.add_query(query));
}

/// Runs `add` on the innermost scope of this thread. Without a nested scope, the
/// function runs `add` on the scope of the current piece of work, see
/// [`ScopeSource`], and otherwise on the app-wide scope.
fn add_to_current_scope<F: FnOnce(&mut Scope)>(add: F) {
    // The closure below takes `add` out of the `Option` only when this thread has
    // a nested scope. Otherwise `add` stays here, and the code after the closure
    // runs `add` on the next scope.
    let mut add = Some(add);
    with_scope_stack(|stack| {
        if let Some(scope) = stack.last_mut()
            && let Some(add) = add.take()
        {
            add(scope);
        }
    });

    if let Some(add) = add.and_then(change_work_scope) {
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

impl<F> WithScope<F> {
    /// Creates the future by calling `make_future` with `scope` on top of the
    /// scope stack of the current thread.
    ///
    /// Use this function when the code that creates the future also runs other
    /// code on the current thread, like the synchronous part of `Service::call`.
    /// [`with_flare_scope`](ScopeFutureExt::with_flare_scope) puts the scope on
    /// the stack only while the future is polled. Before the first poll, a
    /// `configure_scope`, [`glow`] or log line in that other code changes the
    /// app-wide scope.
    ///
    /// The scope of the returned future keeps what `make_future` adds to the
    /// scope. This function takes the scope off the stack when `make_future`
    /// returns. This function also takes the scope off the stack when `make_future`
    /// panics.
    ///
    /// # Examples
    ///
    /// ```
    /// use flareapp_core::{Scope, User, WithScope};
    ///
    /// let future = WithScope::build(Scope::default(), || {
    ///     // This change goes to the scope of the future, not to the app-wide scope.
    ///     flareapp_core::configure_scope(|scope| scope.set_user(User::new("42")));
    ///
    ///     async { /* handle the request */ }
    /// });
    /// ```
    pub fn build<M: FnOnce() -> F>(scope: Scope, make_future: M) -> Self {
        with_scope_stack(|stack| stack.push(scope));
        let mut scope = None;
        let restore = RestoreScopeOnDrop { scope: &mut scope };
        let future = make_future();
        drop(restore);

        Self { future, scope }
    }
}

impl<F: Future> Future for WithScope<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, context: &mut TaskContext<'_>) -> Poll<F::Output> {
        let this = self.project();

        // An async task can move to another thread at each `.await`. So each poll
        // puts the scope on the current thread, and takes the scope back after.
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
/// # Examples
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

/// Returns the scope a report on this thread gets: the app-wide scope, then the
/// scopes of the current pieces of work (see [`ScopeSource`]), then the scopes of
/// this thread on top.
pub(crate) fn current_scope() -> Scope {
    let mut scope = read_app_scope().clone();
    if let Some(source) = SCOPE_SOURCE.get() {
        (source.read)(&mut |work| scope.merge(work));
    }
    with_scope_stack(|stack| {
        for nested in stack.iter() {
            scope.merge(nested);
        }
    });

    scope
}

/// Returns the entry point of the app-wide scope.
pub(crate) fn app_entry_point() -> Option<EntryPoint> {
    read_app_scope().entry_point.clone()
}

/// Returns `true` when a nested scope on this thread has an entry point. This
/// function does not clone the entry point.
pub(crate) fn has_nested_entry_point() -> bool {
    with_scope_stack(|stack| stack.iter().any(|scope| scope.entry_point.is_some())).unwrap_or(false)
}

/// Returns the entry point of the innermost nested scope that has one.
///
/// [`resolve_entry_point`](crate::resolve_entry_point) calls this function first,
/// because a nested scope wins over every span and over the app-wide scope.
pub(crate) fn nested_entry_point() -> Option<EntryPoint> {
    with_scope_stack(|stack| {
        stack
            .iter()
            .rev()
            .find_map(|scope| scope.entry_point.clone())
    })
    .flatten()
}

/// Runs `read` with the entry point of the innermost nested scope that has one.
/// Does not run `read` when no nested scope has an entry point.
///
/// Unlike [`nested_entry_point`], this function does not clone the entry point.
/// The `tracing` layer calls it each time a root span exits, and clones the entry
/// point only when it changed.
///
/// Used by the Flare integrations. Not part of the public API.
#[doc(hidden)]
pub fn with_nested_entry_point<F: FnOnce(&EntryPoint)>(read: F) {
    with_scope_stack(|stack| {
        if let Some(entry_point) = stack
            .iter()
            .rev()
            .find_map(|scope| scope.entry_point.as_ref())
        {
            read(entry_point);
        }
    });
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

/// Removes the innermost scope of this thread when this guard is dropped, also
/// during a panic.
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
    use crate::test_support::block_on;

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
                fields: Vec::new(),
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

    fn query(sql: &str) -> Query {
        Query {
            sql: sql.to_owned(),
            attributes: Vec::new(),
            start_time_unix_nano: 0,
            end_time_unix_nano: 0,
        }
    }

    #[test]
    fn keeps_the_last_hundred_queries() {
        let mut scope = Scope::default();

        for index in 0..105 {
            scope.add_query(query(&index.to_string()));
        }

        assert_eq!(scope.queries.len(), 100);
        assert_eq!(
            scope.queries.front().map(|query| query.sql.as_str()),
            Some("5")
        );
    }

    #[test]
    fn a_query_ends_now_and_starts_its_duration_earlier() {
        let before = now_unix_nanos();
        let inside = with_scope(
            |_| {},
            || {
                add_query(
                    "select * from users where id = ?",
                    Duration::from_millis(3),
                    vec![KeyValue::new("laravel.db.connection", "sqlite")],
                );

                current_scope()
            },
        );

        let query = &inside.queries[0];
        assert_eq!(query.sql, "select * from users where id = ?");
        assert_eq!(
            query.attributes,
            [KeyValue::new("laravel.db.connection", "sqlite")]
        );
        assert!(query.end_time_unix_nano >= before);
        assert_eq!(
            query.end_time_unix_nano - query.start_time_unix_nano,
            3_000_000
        );
    }

    #[test]
    fn a_query_longer_than_the_clock_starts_at_zero() {
        let inside = with_scope(
            |_| {},
            || {
                add_query("select 1", Duration::MAX, Vec::new());

                current_scope()
            },
        );

        assert_eq!(inside.queries[0].start_time_unix_nano, 0);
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

                nested_entry_point()
            },
        );

        assert_eq!(nested, Some(entry_point));
    }

    #[test]
    fn there_is_no_nested_entry_point_outside_a_scope() {
        assert!(!has_nested_entry_point());
    }

    #[test]
    fn a_scope_with_an_entry_point_has_a_nested_entry_point() {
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
                let between = with_scope(|_| {}, nested_entry_point);
                let inside = with_scope(
                    |scope| scope.set_entry_point(inner.clone()),
                    nested_entry_point,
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

    fn user_id(scope: &Scope) -> Option<&str> {
        scope.user.as_ref().map(|user| user.id.as_str())
    }

    #[test]
    fn the_nested_scope_is_visible_while_configure_scope_runs() {
        let seen = with_scope(
            |scope| scope.set_user(User::new("42")),
            || {
                let mut seen = None;
                configure_scope(|scope| {
                    scope.set_context("step", "checkout");
                    seen = Some(current_scope());
                });

                seen
            },
        );

        let seen = seen.unwrap();
        assert_eq!(user_id(&seen), Some("42"));
    }

    #[test]
    fn nested_configure_scope_calls_keep_both_changes() {
        let inside = with_scope(
            |_| {},
            || {
                configure_scope(|scope| {
                    scope.set_context("outer", true);
                    configure_scope(|scope| scope.set_context("inner", true));
                });

                current_scope()
            },
        );

        assert_eq!(
            inside.context.keys().collect::<Vec<_>>(),
            ["inner", "outer"]
        );
    }

    #[test]
    fn a_panic_in_configure_scope_keeps_the_nested_scope() {
        with_scope(
            |scope| scope.set_user(User::new("42")),
            || {
                let result = std::panic::catch_unwind(|| {
                    configure_scope(|_| panic!("boom"));
                });

                assert!(result.is_err());
                assert_eq!(user_id(&current_scope()), Some("42"));
            },
        );
    }

    #[test]
    fn build_runs_the_closure_inside_the_scope() {
        let mut scope = Scope::default();
        scope.set_user(User::new("42"));

        let future = WithScope::build(scope, || {
            configure_scope(|scope| scope.set_context("step", "checkout"));
            let seen = current_scope();

            async move { seen }
        });
        let seen = block_on(future);

        assert_eq!(user_id(&seen), Some("42"));
        assert!(current_scope().user.is_none());
        assert!(!current_scope().context.contains_key("step"));
    }

    #[test]
    fn build_keeps_the_changes_of_the_closure_for_the_future() {
        let future = WithScope::build(Scope::default(), || {
            configure_scope(|scope| scope.set_context("step", "checkout"));
            glow("built", Level::Info, Value::Null);

            async { current_scope() }
        });
        let seen = block_on(future);

        assert_eq!(seen.context.get("step"), Some(&json!("checkout")));
        assert_eq!(glow_names(&seen), ["built"]);
    }

    #[test]
    fn build_removes_the_scope_when_the_closure_panics() {
        let result = std::panic::catch_unwind(|| {
            let mut scope = Scope::default();
            scope.set_context("doomed", true);

            WithScope::build(scope, || -> std::future::Ready<()> { panic!("boom") })
        });

        assert!(result.is_err());
        assert!(!current_scope().context.contains_key("doomed"));
    }

    #[test]
    fn a_nested_configure_scope_keeps_its_change_in_the_app_wide_scope() {
        let _serial = crate::test_support::serial();
        let _reset = crate::test_support::GlobalEntryPoint;

        configure_scope(|_| {
            configure_scope(|scope| scope.set_entry_point(EntryPoint::queue("send-invoice")));
        });

        assert_eq!(app_entry_point(), Some(EntryPoint::queue("send-invoice")));
    }

    thread_local! {
        /// The scope of the piece of work that runs on this thread, for the scope
        /// source of the tests. Other tests keep `None`, so the source does nothing
        /// for them.
        static WORK_SCOPE: RefCell<Option<Scope>> = const { RefCell::new(None) };
    }

    /// Runs `change` on the work scope of this thread, when there is one.
    fn change_test_work_scope(change: &mut ChangeScope<'_>) {
        WORK_SCOPE.with_borrow_mut(|scope| {
            if let Some(scope) = scope {
                change(scope);
            }
        });
    }

    /// Runs `read` on the work scope of this thread, when there is one.
    fn read_test_work_scope(read: &mut ReadScope<'_>) {
        WORK_SCOPE.with_borrow(|scope| {
            if let Some(scope) = scope {
                read(scope);
            }
        });
    }

    /// Runs `work` as a piece of work with a scope of the scope source, and
    /// returns that scope afterwards.
    fn in_work_scope<F: FnOnce()>(work: F) -> Scope {
        set_scope_source(ScopeSource {
            change: change_test_work_scope,
            read: read_test_work_scope,
        });
        WORK_SCOPE.set(Some(Scope::default()));
        work();

        WORK_SCOPE.take().unwrap_or_default()
    }

    #[test]
    fn glows_breadcrumbs_and_queries_go_to_the_scope_of_the_work() {
        let work = in_work_scope(|| {
            glow("cart updated", Level::Info, json!({}));
            add_log_breadcrumb("order placed", Level::Info, Vec::new());
            add_query("select * from carts", Duration::ZERO, Vec::new());
        });

        assert_eq!(glow_names(&work), ["cart updated"]);
        assert_eq!(work.breadcrumbs.len(), 1);
        assert_eq!(work.queries.len(), 1);
        let app = read_app_scope();
        assert!(!glow_names(&app).contains(&"cart updated"));
        assert!(
            !app.breadcrumbs
                .iter()
                .any(|breadcrumb| breadcrumb.message == "order placed")
        );
        assert!(
            !app.queries
                .iter()
                .any(|query| query.sql == "select * from carts")
        );
    }

    #[test]
    fn a_report_gets_the_queries_of_the_work() {
        let mut seen = None;
        in_work_scope(|| {
            add_query("select * from orders", Duration::ZERO, Vec::new());
            seen = Some(current_scope());
        });

        let seen = seen.unwrap_or_default();
        assert!(
            seen.queries
                .iter()
                .any(|query| query.sql == "select * from orders")
        );
    }

    #[test]
    fn configure_scope_changes_the_scope_of_the_work() {
        let work = in_work_scope(|| {
            configure_scope(|scope| scope.set_user(User::new("work-user")));
        });

        assert_eq!(work.user.map(|user| user.id), Some("work-user".to_owned()));
        let app_user = read_app_scope().user.as_ref().map(|user| user.id.clone());
        assert_ne!(app_user.as_deref(), Some("work-user"));
    }

    #[test]
    fn a_report_gets_the_scope_of_the_work_below_the_nested_scopes() {
        let mut seen = None;
        in_work_scope(|| {
            configure_scope(|scope| {
                scope.set_context("step", "work");
                scope.set_context("order", 7);
            });
            with_scope(
                |scope| scope.set_context("step", "nested"),
                || seen = Some(current_scope()),
            );
        });

        let seen = seen.unwrap_or_default();
        assert_eq!(seen.context.get("order"), Some(&json!(7)));
        assert_eq!(seen.context.get("step"), Some(&json!("nested")));
    }

    #[test]
    fn a_nested_scope_wins_over_the_scope_of_the_work() {
        let work = in_work_scope(|| {
            with_scope(|_| {}, || glow("inside", Level::Info, json!({})));
        });

        assert!(work.glows.is_empty());
    }
}
