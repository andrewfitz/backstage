//! Application operations for the isolated child. The stage is created by the
//! verified child entry point and receives requests from its authenticated peer.

use backstage_backend::LaunchRequest;
#[cfg(any(windows, test))]
use backstage_backend::{BackendError, BackendResult};
use backstage_launch::ProcessIdentity;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[cfg(windows)]
mod native;
#[cfg(windows)]
pub use native::Stage;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "camelCase", deny_unknown_fields)]
pub enum Request {
    /// Terminate all stage jobs and seal the stage. After receiving success,
    /// the authenticated parent closes its channel to let the stage exit.
    Shutdown {},
    Launch {
        request: Box<LaunchRequest>,
    },
    List {
        owner: String,
    },
    Windows {
        owner: String,
        app: ProcessIdentity,
    },
    Quit {
        owner: String,
        app: ProcessIdentity,
        force: bool,
    },
    Screenshot {
        owner: String,
        app: ProcessIdentity,
        cwd: PathBuf,
        argv: Vec<String>,
    },
    Query {
        owner: String,
        app: ProcessIdentity,
        argv: Vec<String>,
    },
    /// Cancel the only in-flight query. This transport control has no reply.
    CancelQuery {},
}

#[cfg(any(windows, test))]
fn validate_query(command: &str, sound: bool) -> BackendResult<()> {
    if sound || !matches!(command, "tree" | "find" | "wait") {
        return Err(BackendError::new(
            "isolated stage supports read-only accessibility queries",
        ));
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn owned<T>(
    stored_owner: &str,
    stored_identity: ProcessIdentity,
    owner: &str,
    app: ProcessIdentity,
    value: T,
) -> BackendResult<T> {
    if owner.is_empty() || owner == "user" || owner != stored_owner || app != stored_identity {
        return Err(BackendError::new(
            "no managed app in this isolated stage session matches the requested identity",
        ));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn apps_require_the_owner_and_full_process_identity() {
        let app = ProcessIdentity {
            pid: 72,
            created_at: 11,
        };
        assert!(owned("agent", app, "agent", app, ()).is_ok());
        assert!(owned("agent", app, "other", app, ()).is_err());
        assert!(owned("user", app, "user", app, ()).is_err());
        assert!(
            owned(
                "agent",
                app,
                "agent",
                ProcessIdentity {
                    created_at: 12,
                    ..app
                },
                ()
            )
            .is_err()
        );
    }

    #[test]
    fn request_has_no_handle_or_transport_fields_and_cannot_route_input() {
        let app = json!({"pid": 8, "created_at": 37});
        let request = json!({"operation":"query","owner":"agent","app":app,"argv":["tree"]});
        assert!(serde_json::from_value::<Request>(request.clone()).is_ok());
        let mut extra = request;
        extra["hwnd"] = json!(56);
        assert!(serde_json::from_value::<Request>(extra).is_err());
        assert!(matches!(
            serde_json::from_value::<Request>(json!({"operation":"shutdown"})),
            Ok(Request::Shutdown {})
        ));
        assert!(
            serde_json::from_value::<Request>(json!({"operation":"shutdown","pid":8})).is_err()
        );
        for command in ["tree", "find", "wait"] {
            assert!(validate_query(command, false).is_ok());
        }
        for command in ["click", "action", "focus", "type", "screenshot", "audio"] {
            assert!(validate_query(command, false).is_err());
        }
        assert!(validate_query("wait", true).is_err());
        let mut screenshot = json!({
            "operation": "screenshot", "owner": "agent", "app": app,
            "cwd": ".", "argv": ["screenshot", "--window", "w56"]
        });
        assert!(serde_json::from_value::<Request>(screenshot.clone()).is_ok());
        screenshot["source"] = json!("windowsGraphicsCapture");
        assert!(serde_json::from_value::<Request>(screenshot).is_err());
    }

    #[test]
    fn query_cancel_has_no_app_or_operation_parameters() {
        assert!(matches!(
            serde_json::from_value::<Request>(json!({"operation":"cancelQuery"})),
            Ok(Request::CancelQuery {})
        ));
        assert!(
            serde_json::from_value::<Request>(json!({"operation":"cancelQuery","owner":"agent"}))
                .is_err()
        );
    }
}
