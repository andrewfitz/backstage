use std::{
    io::Write,
    process::{Command, Stdio},
};

use serde_json::{Value, json};

#[test]
fn renders_backend_and_app_actions_without_starting_the_daemon() {
    let fixture = json!({
        "registeredShortcut": "ctrl+alt+shift+b",
        "snapshot": {
            "apps": [
                {
                    "target": {
                        "pid": 101,
                        "birth": 134000000000000001_u64,
                        "name": "Editor",
                        "executable": "Editor.exe",
                        "display": 1,
                        "userOwned": true
                    },
                    "mode": "display",
                    "session": "user"
                },
                {
                    "target": {
                        "pid": 102,
                        "birth": 134000000000000002_u64,
                        "name": "Browser",
                        "executable": "Browser.exe",
                        "userOwned": false
                    },
                    "mode": "isolated",
                    "session": "fixture"
                }
            ],
            "settings": { "mode": "isolated", "startAtLogin": true },
            "display": { "available": false, "suspended": true, "reason": "No active physical display" },
            "isolated": { "available": true, "suspended": false },
            "keepInTray": false,
            "canInstallDisplayDriver": true,
            "defaultHome": true
        }
    });

    let mut process = Command::new(env!("CARGO_BIN_EXE_backstage"))
        .arg("__tray-render")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = process.stdin.take().unwrap();
    stdin
        .write_all(&serde_json::to_vec(&fixture).unwrap())
        .unwrap();
    drop(stdin);
    let output = process.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let menu: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(menu["appCount"], 2);
    assert_eq!(menu["iconVisible"], true);
    assert_eq!(menu["shortcut"], "ctrl+alt+shift+b");
    assert_eq!(menu["send"]["reason"], "No active physical display");
    assert_eq!(menu["apps"][0]["show"]["label"], "Show in Viewer");
    assert_eq!(menu["apps"][0]["forceQuit"]["enabled"], true);
    assert_eq!(menu["apps"][1]["birth"], 134000000000000001_u64);
    assert_eq!(menu["apps"][1]["preview"], "unavailable");
    assert_eq!(menu["apps"][1]["forceQuit"]["enabled"], false);
    assert_eq!(menu["settings"]["isolated"]["checked"], true);
    assert_eq!(menu["settings"]["startAtLogin"]["checked"], true);
}
