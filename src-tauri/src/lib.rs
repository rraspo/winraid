pub mod backup;
mod browse;
pub mod commands;
pub mod config;
pub mod desktop;
pub mod disk_usage;
pub mod editor;
pub mod image_menu;
pub mod media;
mod media_runtime;
mod native;
pub mod pickers;
pub mod remote;
pub mod setup;
pub mod shell;
pub mod size;
pub mod updater;
pub mod transfer;
pub mod verify;
pub mod watcher;

use std::sync::Arc;

use tauri::{Emitter, Manager, RunEvent};

use desktop::logger::LogLevel;
use desktop::tray::{second_instance_effects, starts_hidden, START_HIDDEN_ARG};

pub fn run() {
    let ported: fn(tauri::ipc::Invoke) -> bool = tauri::generate_handler![
        commands::app_version,
        commands::app_get_autostart,
        commands::app_set_autostart,
        commands::window_minimize,
        commands::window_toggle_maximize,
        commands::window_close,
        commands::window_is_maximized,
        commands::config_get,
        commands::config_set,
        commands::log_get_path,
        commands::log_tail,
        commands::log_reveal,
        commands::log_clear,
        commands::log_write,
        commands::activity_tail,
        commands::activity_clear,
        commands::activity_reveal,
        commands::whatsnew_open,
        commands::whatsnew_close,
        commands::tray_open_flyout,
        commands::tray_show_main,
        commands::tray_quit,
        commands::tray_open_connection,
        commands::system_accent_color,
        commands::url_fetch,
        browse::remote_list,
        browse::remote_tree,
        browse::remote_entry_info,
        browse::remote_move,
        browse::remote_copy,
        browse::remote_exec_capable,
        browse::remote_mkdir,
        browse::remote_delete,
        browse::remote_trash_check,
        browse::remote_trash_list,
        browse::remote_trash_restore,
        browse::remote_trash_purge,
        browse::downloads_start,
        browse::downloads_cancel,
        browse::downloads_dismiss,
        browse::downloads_list,
        browse::clipboard_set,
        browse::clipboard_get,
        browse::clipboard_clear,
        browse::local_exists,
        browse::local_stat,
        browse::local_clear_folder,
        browse::ssh_forget_host_key,
        commands::watcher_start,
        commands::watcher_stop,
        commands::watcher_list,
        commands::watcher_pause_all,
        commands::watcher_resume_all,
        media_runtime::cache_thumb_size,
        media_runtime::cache_clear_thumbs,
        media_runtime::cache_invalidate_file,
        media_runtime::cache_video_frame_get,
        media_runtime::cache_video_frame_save,
        media_runtime::remote_media_scan,
        media_runtime::remote_media_cancel,
        media_runtime::remote_media_playability,
        media_runtime::remote_video_frame_rate,
        media_runtime::remote_trim_video,
        media_runtime::remote_rotate_video,
        media_runtime::remote_crop_video,
        media_runtime::remote_edit_cancel,
        media_runtime::trim_capability,
        media_runtime::trim_download_ffmpeg,
        media_runtime::trim_cancel_ffmpeg_download,
        media_runtime::trim_locate_ffmpeg,
        size::commands::remote_size_scan,
        size::commands::remote_size_cancel,
        size::commands::remote_size_scan_subtree,
        size::commands::size_load_cache,
        size::commands::size_save_cache,
        backup::commands::backup_run,
        backup::commands::backup_cancel,
        transfer::runtime::queue_list,
        transfer::runtime::queue_stats,
        transfer::runtime::queue_reduce_completed,
        transfer::runtime::queue_retry,
        transfer::runtime::queue_remove,
        transfer::runtime::queue_clear_done,
        transfer::runtime::queue_clear_stale,
        transfer::runtime::queue_enqueue_batch,
        transfer::runtime::queue_drop_upload,
        transfer::runtime::queue_cancel,
        transfer::runtime::queue_pause,
        transfer::runtime::queue_resume,
        setup::commands::ssh_test,
        setup::commands::ssh_scan_configs,
        setup::commands::ssh_list_dir,
        setup::commands::ssh_mkdir,
        editor::commands::remote_read_file,
        editor::commands::remote_write_file,
        editor::commands::remote_write_file_binary,
        editor::commands::remote_checkout,
        editor::commands::remote_disk_usage,
        editor::commands::remote_verify_clean,
        editor::commands::remote_verify_delete,
        native::dialog_select_folder,
        native::dialog_select_download_path,
        native::local_reveal,
        native::image_context_menu,
        updater::update_check,
        updater::update_install,
    ];

    let app = tauri::Builder::default()
        // Registered first, so a second launch is handed to the running
        // instance before anything else starts in the second process.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(main) = app.get_webview_window(shell::MAIN_WINDOW) {
                let minimized = main.is_minimized().unwrap_or(false);
                shell::apply_effects(app, second_instance_effects(minimized));
            }
        }))
        .plugin(tauri_plugin_autostart::Builder::new().args([START_HIDDEN_ARG]).build())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_clipboard_manager::init())
        .on_menu_event(|app, event| native::on_menu_event(app, event.id().as_ref()))
        .register_asynchronous_uri_scheme_protocol(media::PROTOCOL_SCHEME, |context, request, responder| {
            media_runtime::serve_protocol(context.app_handle().clone(), request, move |response| responder.respond(response));
        })
        .manage(shell::ShellState::default())
        .manage(native::ImageMenuState::default())
        .manage(updater::UpdaterState::default())
        .invoke_handler(move |invoke| {
            // Everything the renderer can call goes through window.winraid, so
            // any app command that is not ported yet is answered here with one
            // structured error instead of an opaque "command not found".
            let command = invoke.message.command().to_string();
            if commands::PORTED.contains(&command.as_str()) || command.starts_with("plugin:") {
                ported(invoke)
            } else {
                invoke.resolver.reject(commands::not_ported(&command));
                true
            }
        })
        .setup(|app| {
            // While the port is in progress this build opens the Electron
            // build's own files in its userData folder and reads and writes
            // the same config.json, Local State, logs folder and
            // activity.json in place. Nothing is copied or migrated, so both
            // builds always see the same connections, saved passwords, pinned
            // host keys, logs and activity history, and either can be
            // launched at any time.
            //
            // WINRAID_USER_DATA points it at another folder instead, the way
            // Electron's --user-data-dir does, so a test run never touches the
            // installed app's files.
            let handle = app.handle().clone();
            let user_data = shell::user_data_dir(&handle);
            let store = match &user_data {
                Ok(dir) => commands::ConfigStore::open(dir),
                Err(reason) => commands::ConfigStore::unavailable(reason.clone()),
            };
            app.manage(store);
            app.manage(shell::LogState::open(user_data.as_deref().ok()));
            app.manage(shell::ActivityState::open(user_data.as_deref().ok()));
            // The download manager spawns its jobs on the runtime it is made in.
            let browse_handle = app.handle().clone();
            let browse = tauri::async_runtime::block_on(async move { browse::BrowseState::new(&browse_handle) });
            let media_pool = browse.pool.clone();
            let size_pool = browse.pool.clone();
            app.manage(browse);
            let media_data = user_data.clone().unwrap_or_else(|_| std::env::temp_dir().join("WinRaid"));
            app.manage(media_runtime::MediaState::new(media_pool, media_data));
            app.manage(size::commands::SizeState::new(&handle, user_data.as_deref().ok(), size_pool));
            app.manage(backup::commands::BackupState::new(&handle));

            let args: Vec<String> = std::env::args().skip(1).collect();
            let start_hidden = starts_hidden(&args);
            let version = handle.package_info().version.to_string();
            let launch = if start_hidden { " hidden in the tray" } else { "" };
            shell::log(&handle, LogLevel::Info, &format!("WinRaid {version} (Tauri shell) started{launch}"));
            match app.state::<commands::ConfigStore>().load_status() {
                Ok(0) => shell::log(&handle, LogLevel::Info, "Settings loaded"),
                Ok(unreadable) => shell::log(
                    &handle,
                    LogLevel::Warn,
                    &format!("Settings loaded; {unreadable} saved password(s) could not be read"),
                ),
                Err(reason) => shell::log(&handle, LogLevel::Error, &format!("Settings could not be loaded: {reason}")),
            }

            shell::create_main_window(&handle, start_hidden)?;
            if let Err(error) = shell::create_tray(&handle) {
                shell::log(&handle, LogLevel::Error, &format!("The tray icon could not be created: {error}"));
            }
            shell::carry_over_autostart_once(&handle);
            shell::whats_new_on_launch(&handle, start_hidden);
            updater::check_on_launch(&handle);
            shell::start_activity_flusher(&handle);
            // Jobs left PENDING by the last session resume from queue.json,
            // the file the Electron build writes too.
            let transfer = user_data.as_deref().ok().map(|dir| Arc::new(transfer::runtime::TransferRuntime::open(&handle, dir)));
            if let Some(runtime) = &transfer {
                app.manage(runtime.clone());
            }
            app.manage(watch_service(&handle, transfer.as_ref()));
            commands::launch_watchers(&handle);
            if let Some(runtime) = &transfer {
                runtime.kick_pending();
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building the WinRaid Tauri shell");

    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            if let Some(service) = handle.try_state::<watcher::service::WatchService>() {
                service.shutdown();
            }
            if let Some(runtime) = handle.try_state::<Arc<transfer::runtime::TransferRuntime>>() {
                runtime.shutdown();
            }
            shell::flush_activity(handle);
            shell::log(handle, LogLevel::Info, "WinRaid quit");
        }
    });
}

/// Takes detected files when there is no queue to put them in (the settings
/// folder could not be located, so no connection exists either).
struct UnavailableSink(watcher::service::LogFn);

impl watcher::service::FileReadySink for UnavailableSink {
    fn file_ready(&mut self, file: watcher::service::FileReady) {
        (self.0)(LogLevel::Error, &format!("The transfer queue is unavailable; not queued: {}", file.rel_path));
    }
}

/// The folder watcher, logging through the desktop logger and handing
/// detected files to the transfer queue.
fn watch_service(
    handle: &tauri::AppHandle,
    transfer: Option<&Arc<transfer::runtime::TransferRuntime>>,
) -> watcher::service::WatchService {
    use watcher::service::{ConnectionFn, LogFn, ServiceDeps, WatchService};

    let log_handle = handle.clone();
    let log: LogFn = Arc::new(move |level, message| shell::log(&log_handle, level, message));
    let status_handle = handle.clone();
    let config_handle = handle.clone();
    let connection: ConnectionFn = Arc::new(move |id| {
        let connections = config_handle.state::<commands::ConfigStore>().get("connections")?;
        connections
            .as_array()?
            .iter()
            .find(|record| record.get("id").and_then(serde_json::Value::as_str) == Some(id))
            .cloned()
    });
    let (sink, already_transferred): (Box<dyn watcher::service::FileReadySink>, watcher::hub::AlreadyTransferred) = match transfer {
        Some(runtime) => (runtime.sink(connection.clone(), log.clone()), runtime.already_transferred()),
        None => (Box::new(UnavailableSink(log.clone())), Arc::new(|_, _| false)),
    };
    WatchService::spawn(ServiceDeps {
        log,
        emit_status: Arc::new(move |payload| {
            let _ = status_handle.emit("watcher:status", payload);
        }),
        connection,
        sink,
        already_transferred,
    })
}
