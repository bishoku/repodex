use std::net::SocketAddr;

use tokio::net::TcpListener;
use tracing::{error, info};
use tracing_subscriber::{fmt, EnvFilter};

use repodex::{build_router, AppState, Config};

#[tokio::main]
async fn main() {
    init_tracing();

    // An emptyDir mounted at /tmp hides directories created at image build time.
    if std::env::var("HOME").as_deref() == Ok("/tmp/repodex-home") {
        if let Err(err) = prepare_home(std::path::Path::new("/tmp/repodex-home")) {
            error!(error = %err, "Cannot initialize Git home");
            std::process::exit(1);
        }
    }

    let config = match Config::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            error!(error = %err, "Failed to load configuration");
            std::process::exit(1);
        }
    };

    let bind_addr: SocketAddr = format!("{}:{}", config.host, config.port)
        .parse()
        .unwrap_or_else(|e| {
            error!(error = %e, "Invalid REPODEX_HOST or REPODEX_PORT");
            std::process::exit(1);
        });

    info!(
        host = %config.host,
        port = config.port,
        data_dir = %config.data_dir.display(),
        max_disk_budget_bytes = config.max_disk_budget_bytes,
        idle_eviction_seconds = config.idle_eviction_seconds,
        sync_ttl_seconds = config.sync_ttl_seconds,
        "Starting repodex server"
    );

    let state = match AppState::new(config) {
        Ok(s) => s,
        Err(err) => {
            error!(error = %err, "Failed to initialize application state");
            std::process::exit(1);
        }
    };

    let app = build_router(state);

    let listener = match TcpListener::bind(bind_addr).await {
        Ok(l) => l,
        Err(err) => {
            error!(addr = %bind_addr, error = %err, "Failed to bind TCP listener");
            std::process::exit(1);
        }
    };

    info!(addr = %bind_addr, "repodex listening");

    if let Err(err) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
    {
        error!(error = %err, "HTTP server terminated with error");
        std::process::exit(1);
    }
}

fn prepare_home(path: &std::path::Path) -> std::io::Result<()> {
    let mut dir = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    match dir.create(path) {
        Err(e)
            if e.kind() == std::io::ErrorKind::AlreadyExists
                && path.symlink_metadata()?.is_dir() =>
        {
            Ok(())
        }
        result => result,
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("repodex=info,tower_http=info"));
    let log_format = std::env::var("LOG_FORMAT").unwrap_or_else(|_| "pretty".to_string());
    if log_format.eq_ignore_ascii_case("json") {
        fmt().with_env_filter(filter).json().init();
    } else {
        fmt().with_env_filter(filter).compact().init();
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    info!("Shutdown signal received, stopping server gracefully");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writable_git_home_survives_container_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("repodex-home");
        prepare_home(&home).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("HOME", &home)
                .args(args)
                .output()
                .unwrap()
        };
        assert!(git(&["config", "--global", "user.name", "Example Bot"])
            .status
            .success());
        prepare_home(&home).unwrap();
        assert_eq!(
            git(&["config", "--global", "user.name"]).stdout,
            b"Example Bot\n"
        );
        #[cfg(unix)]
        {
            let link = tmp.path().join("link");
            std::os::unix::fs::symlink(&home, &link).unwrap();
            assert!(prepare_home(&link).is_err());
        }
    }
}
