mod anc;
mod app;
mod audio;
mod buds;

fn main() -> cosmic::iced::Result {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("PIXELBUDS_LOG")
                .unwrap_or_else(|_| "warn".into()),
        )
        .init();
    cosmic::applet::run::<app::Applet>(())
}
