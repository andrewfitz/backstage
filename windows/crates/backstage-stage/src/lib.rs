//! Application operations for the isolated child. The stage is created by the
//! verified child entry point and receives requests from its authenticated peer.

use backstage_backend::LaunchRequest;
#[cfg(any(windows, test))]
use backstage_backend::{AppTarget, BackendError, BackendResult, LaunchOutcome};
use backstage_launch::ProcessIdentity;
use serde::{Deserialize, Serialize};
#[cfg(any(windows, test))]
use serde_json::{Value, json};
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
fn launch_reply(app: &AppTarget, windows: Vec<Value>) -> BackendResult<Value> {
    let mut reply = json!(LaunchOutcome {
        app: app.clone(),
        result: json!({
            "windows": windows,
            "capabilities": {"realInput": false, "audioMeasurement": false}
        })
    });
    if backstage_ipc::encode_frame(&Ok::<_, BackendError>(&reply)).is_err() {
        // Window discovery is supplemental to the exact launch identity.
        reply["result"]["windows"] = json!([]);
        reply["result"]["windowsOmitted"] = json!(true);
        backstage_ipc::encode_frame(&Ok::<_, BackendError>(&reply))
            .map_err(|error| BackendError::new(error.to_string()))?;
    }
    Ok(reply)
}

#[cfg(any(windows, test))]
fn oversized_read_reply(operation: &str) -> BackendResult<Value> {
    let mut error = BackendError::new(format!(
        "isolated {operation} reply exceeds the 1 MiB limit"
    ));
    error
        .details
        .insert("maxBytes".into(), json!(backstage_ipc::MAX_FRAME_BYTES));
    Err(error)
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

    #[test]
    fn oversized_launch_keeps_identity_and_explicitly_omits_the_window_list() {
        let target = AppTarget {
            pid: 32,
            birth: 101,
            name: "Fixture".into(),
            executable: PathBuf::from("Fixture.exe"),
            app_id: None,
            display: None,
            user_owned: false,
        };
        let receipt = |title| {
            let reply = launch_reply(&target, vec![json!({"title": title})]);
            let frame = backstage_ipc::encode_frame(&reply).unwrap();
            let decoded: BackendResult<Value> = backstage_ipc::read_frame(&frame[..]).unwrap();
            let outcome = serde_json::from_value::<LaunchOutcome>(decoded.unwrap()).unwrap();
            assert_eq!(outcome.app, target);
            outcome.result
        };
        let normal = receipt("Owned window".into());
        assert_eq!(normal["windows"], json!([{"title":"Owned window"}]));
        assert!(normal.get("windowsOmitted").is_none());
        let oversized = receipt("x".repeat(backstage_ipc::MAX_FRAME_BYTES));
        assert_eq!(oversized["windows"], json!([]));
        assert_eq!(oversized["windowsOmitted"], true);
        assert_eq!(oversized["capabilities"]["realInput"], false);
    }

    #[test]
    fn read_reply_errors_keep_the_operation_and_frame_limit() {
        for operation in ["query", "list", "windows"] {
            let frame = backstage_ipc::encode_frame(&oversized_read_reply(operation)).unwrap();
            let reply: BackendResult<Value> = backstage_ipc::read_frame(&frame[..]).unwrap();
            let error = reply.unwrap_err();
            assert!(error.error.contains(operation));
            assert_eq!(error.details["maxBytes"], backstage_ipc::MAX_FRAME_BYTES);
        }
    }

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
