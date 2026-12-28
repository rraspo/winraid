use std::path::Path;
use std::sync::Mutex;

use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, State, WebviewWindow};

use crate::config::{Config, ConfigError, ElectronPaths, OsCrypt};

/// Command names with a real implementation. Anything else the renderer
/// invokes is answered with `not_ported`.
pub const PORTED: &[&str] = &[
    "app_version",
    "window_minimize",
    "window_toggle_maximize",
    "window_close",
    "window_is_maximized",
    "config_get",
    "config_set",
];

#[derive(Debug, Serialize)]
pub struct CommandError {
    pub code: &'static str,
    pub message: String,
}

pub fn not_ported(command: &str) -> CommandError {
    CommandError {
        code: "NOT_PORTED",
        message: format!("Not available in this build yet: {command}"),
    }
}

#[tauri::command]
pub fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

#[tauri::command]
pub fn window_minimize(window: WebviewWindow) -> Result<(), String> {
    window.minimize().map_err(|error| error.to_string())
}

#[tauri::command]
pub fn window_toggle_maximize(window: WebviewWindow) -> Result<(), String> {
    let result = if window.is_maximized().map_err(|error| error.to_string())? {
        window.unmaximize()
    } else {
        window.maximize()
    };
    result.map_err(|error| error.to_string())
}

#[tauri::command]
pub fn window_close(window: WebviewWindow) -> Result<(), String> {
    window.close().map_err(|error| error.to_string())
}

#[tauri::command]
pub fn window_is_maximized(window: WebviewWindow) -> Result<bool, String> {
    window.is_maximized().map_err(|error| error.to_string())
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// The open config, shared by every command. Holds the load error instead
/// when `config.json` could not be read, so the file is never replaced by
/// defaults and every config command reports why.
pub struct ConfigStore {
    state: Mutex<Result<Config, String>>,
}

impl ConfigStore {
    /// Opens the Electron build's files under `user_data`. Neither file is
    /// written here: Local State is only ever read, and `config.json` is
    /// written only by a later `config_set`.
    pub fn open(user_data: &Path) -> ConfigStore {
        let paths = ElectronPaths::under(user_data);
        let crypto = match OsCrypt::from_local_state(&paths.local_state) {
            Ok(crypto) => Some(crypto),
            Err(error) => {
                eprintln!("[config] saved passwords cannot be decrypted or encrypted: {error}");
                None
            }
        };
        let state = Config::load(&paths.config_file, crypto).map_err(|error| error.to_string());
        match &state {
            Ok(config) => {
                for issue in config.secret_issues() {
                    eprintln!(
                        "[config] a saved {:?} of connection \"{}\" could not be read: {}",
                        issue.field, issue.connection_id, issue.error
                    );
                }
            }
            Err(reason) => eprintln!("[config] {reason}"),
        }
        ConfigStore { state: Mutex::new(state) }
    }

    /// A store that could not be opened at all.
    pub fn unavailable(reason: String) -> ConfigStore {
        ConfigStore { state: Mutex::new(Err(reason)) }
    }

    fn with<T>(&self, action: impl FnOnce(&mut Config) -> Result<T, CommandError>) -> Result<T, CommandError> {
        let mut guard = self.state.lock().map_err(|_| CommandError {
            code: "CONFIG_UNAVAILABLE",
            message: "The settings store is unavailable after an internal error.".to_string(),
        })?;
        match guard.as_mut() {
            Ok(config) => action(config),
            Err(reason) => Err(CommandError { code: "CONFIG_UNAVAILABLE", message: reason.clone() }),
        }
    }
}

/// `config:get` in `electron/main.js`: the whole config with no key, or the
/// value at a dotted key (`null` when absent). Saved passwords are returned
/// decrypted, as the Electron handler returns `getConfig()`, whose in-memory
/// view holds plaintext: the renderer's connection editor shows and re-sends
/// them.
pub fn config_get_reply(config: &Config, args: &[Value]) -> Result<Value, CommandError> {
    match args.first() {
        None | Some(Value::Null) => Ok(config.get_all()),
        Some(Value::String(key)) => Ok(config.get(key).unwrap_or(Value::Null)),
        Some(_) => Err(CommandError { code: "INVALID_ARGUMENT", message: "A config key must be a string.".to_string() }),
    }
}

/// `config:set` in `electron/main.js`: `{}` on success, `{ warning:
/// 'encryption-unavailable' }` when a password had to be stored in plaintext,
/// `{ error: 'forbidden key' }` for a key outside the renderer allowlist.
pub fn config_set_reply(config: &mut Config, args: Vec<Value>) -> Result<Value, CommandError> {
    let mut args = args.into_iter();
    let key = args.next();
    let value = args.next().unwrap_or(Value::Null);
    let Some(Value::String(key)) = key else {
        eprintln!("[config] refused a config write with a non-string key");
        return Ok(json!({ "error": "forbidden key" }));
    };
    match config.set_from_renderer(&key, value) {
        Ok(outcome) if outcome.encryption_warning => Ok(json!({ "warning": "encryption-unavailable" })),
        Ok(_) => Ok(json!({})),
        Err(ConfigError::ForbiddenKey(_)) => {
            eprintln!("[config] refused config write to \"{key}\": not in the allowlist");
            Ok(json!({ "error": "forbidden key" }))
        }
        Err(ConfigError::InvalidKey(_)) => {
            eprintln!("[config] refused config write to \"{key}\": malformed key");
            Ok(json!({ "error": "invalid key" }))
        }
        Err(error) => Err(CommandError { code: "CONFIG_WRITE_FAILED", message: error.to_string() }),
    }
}

#[tauri::command]
pub fn config_get(args: Vec<Value>, store: State<'_, ConfigStore>) -> Result<Value, CommandError> {
    store.with(|config| config_get_reply(config, &args))
}

#[tauri::command]
pub fn config_set(args: Vec<Value>, store: State<'_, ConfigStore>) -> Result<Value, CommandError> {
    store.with(|config| config_set_reply(config, args))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn config_file(dir: &Path, content: &str) -> std::path::PathBuf {
        let folder = dir.join("WinRaid");
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("config.json");
        fs::write(&path, content).unwrap();
        path
    }

    fn store_with(content: &str) -> (tempfile::TempDir, std::path::PathBuf, ConfigStore) {
        let dir = tempfile::tempdir().unwrap();
        let path = config_file(dir.path(), content);
        let store = ConfigStore::open(dir.path());
        (dir, path, store)
    }

    const ONE_CONNECTION: &str = r#"{
        "browse": { "cacheMode": "tree" },
        "connections": [ { "id": "c1", "type": "sftp", "sftp": { "host": "nas.local", "password": "plain-secret" } } ]
    }"#;

    #[test]
    fn not_ported_error_is_structured() {
        let value = serde_json::to_value(not_ported("queue_pause")).unwrap();
        assert_eq!(value["code"], "NOT_PORTED");
        assert_eq!(value["message"], "Not available in this build yet: queue_pause");
    }

    #[test]
    fn config_commands_are_ported() {
        assert!(PORTED.contains(&"config_get"));
        assert!(PORTED.contains(&"config_set"));
    }

    #[test]
    fn config_get_without_a_key_returns_the_whole_view_with_plaintext_passwords() {
        let (_dir, _path, store) = store_with(ONE_CONNECTION);
        let all = store.with(|config| config_get_reply(config, &[])).unwrap();
        assert_eq!(all["browse"]["cacheMode"], json!("tree"));
        assert_eq!(all["browse"]["cacheMutation"], json!("update"), "merged over the defaults");
        assert_eq!(all["connections"][0]["sftp"]["password"], json!("plain-secret"));

        let with_null = store.with(|config| config_get_reply(config, &[Value::Null])).unwrap();
        assert_eq!(with_null, all);
    }

    #[test]
    fn config_get_with_a_key_returns_the_value_or_null() {
        let (_dir, _path, store) = store_with(ONE_CONNECTION);
        assert_eq!(store.with(|config| config_get_reply(config, &[json!("browse.cacheMode")])).unwrap(), json!("tree"));
        assert_eq!(store.with(|config| config_get_reply(config, &[json!("nothing.here")])).unwrap(), Value::Null);
    }

    #[test]
    fn config_get_refuses_a_non_string_key() {
        let (_dir, _path, store) = store_with(ONE_CONNECTION);
        let error = store.with(|config| config_get_reply(config, &[json!(5)])).unwrap_err();
        assert_eq!(error.code, "INVALID_ARGUMENT");
    }

    #[test]
    fn config_set_saves_an_allowlisted_key_and_returns_an_empty_object() {
        let (_dir, path, store) = store_with(ONE_CONNECTION);
        let reply = store.with(|config| config_set_reply(config, vec![json!("browse.cacheMode"), json!("none")])).unwrap();
        assert_eq!(reply, json!({}));
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["browse"]["cacheMode"], json!("none"));
        assert_eq!(store.with(|config| config_get_reply(config, &[json!("browse.cacheMode")])).unwrap(), json!("none"));
    }

    #[test]
    fn config_set_refuses_a_backend_key_like_the_electron_handler() {
        let (_dir, path, store) = store_with(ONE_CONNECTION);
        let before = fs::read_to_string(&path).unwrap();
        for args in [
            vec![json!("knownHostKeys"), json!({})],
            vec![json!("stoppedWatchers"), json!([])],
            vec![json!(42), json!(1)],
            vec![],
        ] {
            let reply = store.with(|config| config_set_reply(config, args.clone())).unwrap();
            assert_eq!(reply, json!({ "error": "forbidden key" }), "for {args:?}");
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn config_set_reports_a_malformed_key() {
        let (_dir, path, store) = store_with(ONE_CONNECTION);
        let before = fs::read_to_string(&path).unwrap();
        let reply = store.with(|config| config_set_reply(config, vec![json!("browse..cacheMode"), json!(1)])).unwrap();
        assert_eq!(reply, json!({ "error": "invalid key" }));
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn config_set_warns_when_a_new_password_is_stored_without_encryption() {
        // No Local State in the temp folder, so no key is available.
        let (_dir, _path, store) = store_with(ONE_CONNECTION);
        let mut connections = store.with(|config| config_get_reply(config, &[json!("connections")])).unwrap();
        connections[0]["sftp"]["password"] = json!("a-new-secret");
        let reply = store.with(|config| config_set_reply(config, vec![json!("connections"), connections])).unwrap();
        assert_eq!(reply, json!({ "warning": "encryption-unavailable" }));
    }

    #[test]
    fn a_config_file_that_cannot_be_read_makes_every_command_fail_and_is_left_alone() {
        let (_dir, path, store) = store_with("{ not json");
        let get = store.with(|config| config_get_reply(config, &[])).unwrap_err();
        assert_eq!(get.code, "CONFIG_UNAVAILABLE");
        let set = store.with(|config| config_set_reply(config, vec![json!("browse.cacheMode"), json!("none")])).unwrap_err();
        assert_eq!(set.code, "CONFIG_UNAVAILABLE");
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ not json");
    }

    #[test]
    fn a_missing_config_file_reads_as_the_defaults_and_is_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::open(dir.path());
        let all = store.with(|config| config_get_reply(config, &[])).unwrap();
        assert_eq!(all, crate::config::defaults());
        assert!(!dir.path().join("WinRaid").exists());
    }
}
