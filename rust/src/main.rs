use std::{
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use osudash::{
    ReplayAnalysis,
    config::{AnalyzeArgs, Cli, Command, ImportArgs, ServeArgs, StorageArgs},
    ingest, osu_api, server, startup,
    storage::Store,
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    tracing_subscriber::fmt()
        .with_writer(io::stderr)
        .with_ansi(io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none())
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    if let Err(error) = run(Cli::parse()).await {
        let _ = writeln!(io::stderr().lock(), "{error:#}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Some(Command::Serve(args)) => serve(args).await,
        Some(Command::Import(args)) => import(args).await,
        Some(Command::Analyze(args)) => analyze(args),
        Some(Command::Startup { action }) => {
            writeln!(io::stdout().lock(), "{}", startup::run(action)?)?;
            Ok(())
        }
        None => serve(ServeArgs::from_environment()?).await,
    }
}

fn analyze(args: AnalyzeArgs) -> Result<()> {
    let analysis = ReplayAnalysis::new(args.maps)?;
    let report = analysis.analyze_file(&args.replay, args.frames)?;
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, &report)?;
    writeln!(stdout)?;
    Ok(())
}

async fn import(args: ImportArgs) -> Result<()> {
    let sources = args.storage.replay_sources()?;
    let has_sources = !sources.is_empty();
    ensure!(
        has_sources || args.storage.legacy_scores.is_some(),
        "pass --exports or --stable-replays for your replay directory, or --legacy-scores for a legacy score history"
    );
    let database = prepare_storage(args.storage).await?;
    if !has_sources {
        return Ok(());
    }
    if args.once {
        let summary =
            tokio::task::spawn_blocking(move || ingest::scan_once(&sources, &database)).await??;
        let mut stdout = io::stdout().lock();
        serde_json::to_writer(&mut stdout, &summary)?;
        writeln!(stdout)?;
        return Ok(());
    }
    let shutdown = CancellationToken::new();
    let signals = tokio::spawn(cancel_on_signal(shutdown.clone()));
    let result = ingest::watch(sources, database, shutdown).await;
    signals.abort();
    result
}

async fn serve(args: ServeArgs) -> Result<()> {
    args.validate_bind()?;
    let sources = args.storage.replay_sources()?;
    ensure!(
        !args.analyze_after_exit || !sources.is_empty(),
        "deferred analysis requires a replay source directory"
    );
    let analyzer = ReplayAnalysis::new(args.maps.with_default_lazer_files(&sources))?;
    let database = prepare_storage(args.storage).await?;
    let cache_dir = database
        .parent()
        .context("database file has no parent directory")?
        .join("osu-api");
    let shutdown = CancellationToken::new();
    let updates = server::ReplayUpdates::new(shutdown.clone(), args.analyze_after_exit);
    let service = server::ReplayService::new(
        database.clone(),
        cache_dir.clone(),
        sources.clone(),
        analyzer,
        updates.clone(),
    );
    let routes = osu_api::routes(cache_dir, Some(database.clone()))?.merge(service.routes());
    let deferred = args
        .analyze_after_exit
        .then(|| tokio::spawn(async move { service.run_deferred(args.osu_process).await }));
    let signals = tokio::spawn(cancel_on_signal(shutdown.clone()));
    let watch = (!sources.is_empty()).then(|| {
        let shutdown = shutdown.clone();
        tokio::spawn(ingest::watch_with_notices(
            sources,
            database,
            shutdown,
            Some(updates.ingestion_notices()),
            None,
        ))
    });
    let serve = server::serve(
        args.bind,
        args.frontend_dir,
        args.replay_report,
        routes,
        shutdown.clone(),
    );
    let result = if let Some(watch) = watch {
        run_with_watcher(serve, watch, &shutdown).await
    } else {
        serve.await
    };
    shutdown.cancel();
    signals.abort();
    let worker = if let Some(task) = deferred {
        task.await.context("join deferred replay analysis")
    } else {
        Ok(())
    };
    result?;
    worker
}

async fn run_with_watcher(
    serve: impl Future<Output = Result<()>>,
    mut watch: JoinHandle<Result<()>>,
    shutdown: &CancellationToken,
) -> Result<()> {
    tokio::pin!(serve);
    tokio::select! {
        server = &mut serve => {
            shutdown.cancel();
            let watcher = watch.await.context("join replay watcher");
            server?;
            watcher?
        }
        watcher = &mut watch => {
            let signalled = shutdown.is_cancelled();
            shutdown.cancel();
            let server = serve.await;
            watcher.context("join replay watcher")??;
            ensure!(signalled, "replay watcher stopped unexpectedly");
            server
        }
    }
}

async fn prepare_storage(storage: StorageArgs) -> Result<PathBuf> {
    let database = std::path::absolute(storage.database_path()?)?;
    tokio::task::spawn_blocking(move || {
        let mut store = Store::open(&database)?;
        if let Some(path) = storage.legacy_scores.as_deref() {
            let imported = store.migrate_legacy_scores(path)?;
            tracing::info!(imported, "Imported legacy score history");
        }
        Ok(database)
    })
    .await
    .context("initialize local replay storage")?
}

async fn cancel_on_signal(shutdown: CancellationToken) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = terminate.recv() => {},
            }
            shutdown.cancel();
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
    shutdown.cancel();
}
