//! Test support for the connection-setup tests: a `SetupConnector` that hands
//! out the in-memory NAS of `remote_common`, records how it was used and can
//! fail or hang on demand.
#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use winraid_lib::remote::ssh::{ConnectFailure, SshTarget};
use winraid_lib::setup::SetupConnector;

use crate::remote_common::FakeNas;

/// A deadline short enough for a test, long enough that a healthy fake is
/// never cut off.
pub const SHORT_TIMEOUT: Duration = Duration::from_millis(80);

/// A deadline a test never expects to hit.
pub const LONG_TIMEOUT: Duration = Duration::from_secs(30);

/// What the fake connector does when asked to connect.
enum Behaviour {
    Nas(Arc<FakeNas>),
    Fail(ConnectFailure),
    /// Never answers, as a host that swallows the SYN.
    Hang,
}

/// What one `connect` call was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeenTarget {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<String>,
    pub key_path: Option<String>,
}

pub struct FakeConnector {
    behaviour: Behaviour,
    connects: AtomicUsize,
    closes: AtomicUsize,
    targets: Mutex<Vec<SeenTarget>>,
}

impl FakeConnector {
    fn with(behaviour: Behaviour) -> FakeConnector {
        FakeConnector { behaviour, connects: AtomicUsize::new(0), closes: AtomicUsize::new(0), targets: Mutex::new(Vec::new()) }
    }

    /// Connections succeed and run against `nas`.
    pub fn serving(nas: &Arc<FakeNas>) -> FakeConnector {
        FakeConnector::with(Behaviour::Nas(nas.clone()))
    }

    /// Connections fail with `message`.
    pub fn failing(message: &str) -> FakeConnector {
        FakeConnector::with(Behaviour::Fail(ConnectFailure { message: message.to_string(), io_kind: None }))
    }

    /// Connections fail as a refused TCP connect does.
    pub fn refused(message: &str) -> FakeConnector {
        FakeConnector::with(Behaviour::Fail(ConnectFailure {
            message: message.to_string(),
            io_kind: Some(std::io::ErrorKind::ConnectionRefused),
        }))
    }

    /// Connections never complete.
    pub fn hanging() -> FakeConnector {
        FakeConnector::with(Behaviour::Hang)
    }

    /// How many times `connect` was called.
    pub fn connects(&self) -> usize {
        self.connects.load(Ordering::SeqCst)
    }

    /// How many sessions were closed.
    pub fn closes(&self) -> usize {
        self.closes.load(Ordering::SeqCst)
    }

    pub fn targets(&self) -> Vec<SeenTarget> {
        self.targets.lock().unwrap().clone()
    }
}

impl SetupConnector for FakeConnector {
    type Session = FakeNas;

    async fn connect(&self, target: &SshTarget) -> Result<Arc<FakeNas>, ConnectFailure> {
        self.connects.fetch_add(1, Ordering::SeqCst);
        self.targets.lock().unwrap().push(SeenTarget {
            host: target.host.clone(),
            port: target.port,
            username: target.username.clone(),
            password: target.password.clone(),
            key_path: target.key_path.clone(),
        });
        match &self.behaviour {
            Behaviour::Nas(nas) => Ok(nas.clone()),
            Behaviour::Fail(failure) => Err(failure.clone()),
            Behaviour::Hang => std::future::pending().await,
        }
    }

    async fn close(&self, _session: Arc<FakeNas>) {
        self.closes.fetch_add(1, Ordering::SeqCst);
    }
}

/// A valid candidate connection.
pub fn cfg() -> Value {
    json!({ "host": "nas.local", "port": 22, "username": "admin", "password": "secret" })
}

/// `cfg()` with one field replaced (or added, or removed with `Value::Null`
/// by passing `None` to `without`).
pub fn cfg_with(field: &str, value: Value) -> Value {
    let mut candidate = cfg();
    candidate[field] = value;
    candidate
}

pub fn cfg_without(field: &str) -> Value {
    let mut candidate = cfg();
    candidate.as_object_mut().unwrap().remove(field);
    candidate
}

/// `{ ok: false, error }`, exactly: no other key.
pub fn failure_reply(error: &str) -> Value {
    json!({ "ok": false, "error": error })
}
