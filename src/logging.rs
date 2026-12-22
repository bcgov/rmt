use tracing::{Level, level_filters::LevelFilter};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

/// Logs everything up to `level`, from the service and its libraries, as flat JSON on stdout.
///
/// Call once, at startup.
pub fn init(level: Level) {
    let mut json = json_subscriber::layer().flatten_event(true);
    json.inner_layer_mut()
        .add_static_field("service", env!("CARGO_PKG_NAME").into());

    tracing_subscriber::registry()
        .with(LevelFilter::from_level(level))
        .with(json)
        .init();
}
