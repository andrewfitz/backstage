#![cfg(test)]
#![allow(
    dead_code,
    reason = "Witness modules also contain native probe entry points"
)]

mod causal;
mod coverage;
mod recording_trace;
mod render_tap;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn emit(_value: serde_json::Value) -> Result<()> {
    panic!("Portable witness tests do not emit native probe events")
}
