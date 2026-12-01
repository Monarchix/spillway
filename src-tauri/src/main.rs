// Release builds open no console window; debug builds keep one for tracing.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use spillway::app_state::{self, AppState};
use spillway::commands;
use spillway::store::db;

fn main() {
    // Must run before anything creates the new data folder.
    app_state::migrate_legacy_data();

    // Log to a rolling file next to the database.
    //
    // A release build has no console, so without this a failure mid-transfer
    // leaves nothing behind to look at — which is exactly the position the first
    // real run put us in. The guard must outlive main or the writer thread is
    // torn down and the tail of the log is lost.
    let log_dir = app_state::data_dir();
    let _log_guard = match std::fs::create_dir_all(&log_dir) {
        Ok(()) => {
            if let Err(e) = app_state::restrict_to_owner(&log_dir) {
                eprintln!("could not make {} private: {e}", log_dir.display());
            }
            let appender = tracing_appender::rolling::daily(&log_dir, "spillway.log");
            let (writer, guard) = tracing_appender::non_blocking(appender);
            tracing_subscriber::fmt()
                .with_writer(writer)
                .with_ansi(false)
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| "spillway=debug".into()),
                )
                .init();
            Some(guard)
        }
        Err(e) => {
            eprintln!("could not create {}: {e}", log_dir.display());
            tracing_subscriber::fmt().init();
            None
        }
    };

    tracing::info!(version = env!("CARGO_PKG_VERSION"), "Spillway starting");

    let conn = match db::open(&app_state::db_path()) {
        Ok(c) => c,
        Err(e) => {
            // Nothing works without the manifest, so fail loudly and early rather
            // than opening a window that cannot do anything.
            eprintln!("Could not open the Spillway database: {e}");
            std::process::exit(1);
        }
    };

    // An upload row left `uploading` belongs to a process that is gone. Its
    // session survives, so resetting it is all a resume needs.
    if let Err(e) = spillway::store::uploads::reset_interrupted(&conn) {
        tracing::warn!(error = %e, "could not reset interrupted uploads");
    }

    let state = AppState::new(conn);
    // Settings used to live only in memory, so every restart quietly reset the
    // concurrency sliders — unhelpful when the reason you lowered them was to
    // stop Google throttling you.
    commands::load_settings_into(&state);
    // Clear what no unfinished file can resume, and deleted jobs' folders, from
    // every temp folder this library has used. On its own thread: one may be on
    // a network share that hangs, and the window must open regardless. Runs
    // that start meanwhile wait for it, so it never sees their new files.
    {
        let conn = std::sync::Arc::clone(&state.conn);
        let temp = state.config.lock().ok().and_then(|c| c.temp_dir.clone());
        std::thread::spawn(move || {
            spillway::engine::scheduler::sweep_all_temp(&conn, temp.as_deref());
        });
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .manage(state)
        .setup(|app| {
            commands::spawn_schedule_ticker(app.handle().clone());
            // Starts the local control endpoint only if the user left it on.
            spillway::control::start_if_enabled(app.handle());
            // A tray icon that fails to install is a missing convenience, not a
            // reason to refuse to start.
            if let Err(e) = commands::install_tray(app.handle()) {
                tracing::warn!(error = %e, "could not install the tray icon");
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::setup_status,
            commands::save_client_credentials,
            commands::save_api_key,
            commands::sign_in,
            commands::sign_out,
            commands::list_jobs,
            commands::preview_link,
            commands::create_job,
            commands::sync_job,
            commands::pause_job,
            commands::delete_job,
            commands::relocate_job,
            commands::change_destination,
            commands::get_settings,
            commands::set_settings,
            commands::job_file_rows,
            commands::job_folder_rows,
            commands::data_folder,
            commands::recent_log,
            commands::scan_local_folder,
            commands::job_failures,
            commands::check_space,
            commands::set_job_exclusions,
            commands::get_job_exclusions,
            commands::cancel_file,
            commands::retry_file,
            commands::retry_all_files,
            commands::active_paths,
            commands::set_job_priorities,
            commands::get_job_priorities,
            commands::reveal_file,
            commands::reveal_folder,
            commands::open_in_drive,
            commands::open_file,
            commands::interrupted_jobs,
            commands::verify_job,
            commands::test_proxy,
            spillway::control::control_status,
            spillway::control::set_control,
            spillway::upload_commands::create_upload,
            spillway::upload_commands::create_file_upload,
            spillway::upload_commands::list_uploads,
            spillway::upload_commands::start_upload,
            spillway::upload_commands::pause_upload,
            spillway::upload_commands::stop_upload,
            spillway::upload_commands::delete_upload,
            spillway::upload_commands::upload_file_rows,
            spillway::upload_commands::running_uploads,
        ])
        .build(tauri::generate_context!())
        .unwrap_or_else(|e| {
            eprintln!("Spillway failed to start: {e}");
            std::process::exit(1);
        })
        .run(|_app, event| {
            // The file advertises a token that dies with this process.
            if matches!(event, tauri::RunEvent::Exit) {
                spillway::control::remove_info_file();
            }
        });
}
