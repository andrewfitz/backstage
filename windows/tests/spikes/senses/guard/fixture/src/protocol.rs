use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Baseline,
    Unguarded,
    Guarded,
    PreShow,
    FocusControl,
    FocusRepeat,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Unguarded => "unguarded",
            Self::Guarded => "guarded",
            Self::PreShow => "pre-show",
            Self::FocusControl => "focus-control",
            Self::FocusRepeat => "focus-repeat",
        }
    }

    pub fn cooperative(self) -> bool {
        matches!(self, Self::Guarded | Self::PreShow)
    }
}

#[derive(Debug)]
pub struct Config {
    pub nonce: String,
    pub mode: Mode,
    pub x: i32,
    pub y: i32,
}

pub fn config(args: &[String]) -> io::Result<Config> {
    let [nonce_flag, nonce, mode_flag, mode, x_flag, x, y_flag, y] = args else {
        return Err(bad_config());
    };
    if nonce_flag != "--run-nonce"
        || mode_flag != "--mode"
        || x_flag != "--x"
        || y_flag != "--y"
        || nonce.is_empty()
        || nonce.len() > 128
        || !nonce
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(bad_config());
    }
    let mode = match mode.as_str() {
        "baseline" => Mode::Baseline,
        "unguarded" => Mode::Unguarded,
        "guarded" => Mode::Guarded,
        "pre-show" => Mode::PreShow,
        "focus-control" => Mode::FocusControl,
        "focus-repeat" => Mode::FocusRepeat,
        _ => return Err(bad_config()),
    };
    Ok(Config {
        nonce: nonce.clone(),
        mode,
        x: x.parse().map_err(|_| bad_config())?,
        y: y.parse().map_err(|_| bad_config())?,
    })
}

fn bad_config() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "usage: e8-fixture --run-nonce NONCE --mode baseline|unguarded|guarded|pre-show|focus-control|focus-repeat --x X --y Y",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_modes_and_coordinates() {
        for mode in [
            Mode::Baseline,
            Mode::Unguarded,
            Mode::Guarded,
            Mode::PreShow,
            Mode::FocusControl,
            Mode::FocusRepeat,
        ] {
            let arguments = [
                "--run-nonce",
                "trial-01",
                "--mode",
                mode.name(),
                "--x",
                "-800",
                "--y",
                "42",
            ]
            .map(str::to_owned);
            let parsed = config(&arguments).unwrap();
            assert_eq!(
                (parsed.nonce.as_str(), parsed.mode, parsed.x, parsed.y),
                ("trial-01", mode, -800, 42)
            );
        }
        assert!(config(&[]).is_err());
        assert!(Mode::PreShow.cooperative());
    }
}
