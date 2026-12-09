use linkedin_live_broadcaster::{
    config::Credentials,
    linkedin::LinkedInClient,
    web::{AppConfig, AppState, DEFAULT_ADDR, router},
};
use std::{net::SocketAddr, process::ExitCode};

#[tokio::main]
async fn main() -> ExitCode {
    if let Err(err) = run().await {
        eprintln!("Error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::current_dir()?;
    let addr = SocketAddr::from(DEFAULT_ADDR);
    let credentials = Credentials::load(&root);
    let linkedin = LinkedInClient::new()?;
    let config = AppConfig::local(root, addr.port());
    let state = AppState::build(config, credentials, linkedin)?;

    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("LinkedIn Live control panel listening on http://{addr}");
    println!("Press Ctrl+C to stop.");

    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sigterm.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}
