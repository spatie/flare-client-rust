use laravel::foundation::ApplicationBuilder;
use laravel::{Application, inertia, model};

use flareapp::laravel::Flare;

use crate::http::middleware::{HandleInertiaRequests, example_middleware};
use crate::models::User;
use crate::routes;

laravel::db::migrations!(fn migrations = "database/migrations");

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_providers(|providers| {
            providers.add(flareapp::laravel::provider(flareapp::config!()).user(|user: &User| {
                flareapp::User::new(user.id.to_string())
                    .email(&user.email)
                    .name(&user.name)
            }));
        })
        .with_config(|config, _| {
            let flare = config.section_mut::<Flare>();
            flare.traces_sample_rate = Some(1.0);
            flare.debug = Some(true);
            flare.send_logs = Some(tracing::Level::INFO);
        })
        .with_migrations(migrations())
        .with_schema(laravel::db::schema!("database/schema"))
        .with_auth(|auth, _| {
            auth.session::<model::Users<User>>();
        })
        .with_routing(|routing, _| {
            routing
                .web(routes::web::routes)
                .api(routes::api::routes)
                .channels(routes::channels::routes)
                .health("/up");
        })
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(inertia::middleware(HandleInertiaRequests))
                    .append(example_middleware);
            });
        })
}

pub fn create() -> Application {
    configure().create()
}
