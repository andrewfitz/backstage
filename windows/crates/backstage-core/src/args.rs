use crate::settings::{Mode, parse_switch};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

static SPEC: LazyLock<Spec> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../spec/commands.json"))
        .expect("valid command registry")
});

#[derive(Deserialize)]
struct Spec {
    options: BTreeMap<String, OptionSpec>,
    commands: BTreeMap<String, CommandSpec>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    Flag,
    Value,
    OptionalInlineValue,
}

#[derive(Deserialize)]
struct OptionSpec {
    kind: Kind,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    platforms: Vec<String>,
    #[serde(default)]
    repeatable: bool,
    #[serde(default)]
    values: Vec<String>,
}

#[derive(Deserialize)]
struct CommandSpec {
    description: String,
    aliases: Vec<String>,
    positional: Arity,
    options: Vec<String>,
    #[serde(default)]
    passthrough: bool,
    #[serde(default)]
    platforms: Vec<String>,
    #[serde(default)]
    variants: Vec<Variant>,
    #[serde(default)]
    subcommands: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    windows: WindowsSpec,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WindowsSpec {
    #[serde(default)]
    add_options: Vec<String>,
    #[serde(default)]
    remove_options: Vec<String>,
    #[serde(default)]
    add_subcommands: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
struct Arity {
    min: usize,
    max: Option<usize>,
}

#[derive(Deserialize)]
struct Variant {
    first: Option<String>,
    flag: Option<String>,
    option: Option<String>,
    positional: Arity,
    options: Option<Vec<String>>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ArgError(pub String);

impl std::fmt::Display for ArgError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ArgError {}

fn fail<T>(message: impl Into<String>) -> Result<T, ArgError> {
    Err(ArgError(message.into()))
}

fn windows(platforms: &[String]) -> bool {
    platforms.is_empty() || platforms.iter().any(|platform| platform == "windows")
}

fn command_spec(name: &str) -> Option<(&'static str, &'static CommandSpec)> {
    SPEC.commands.iter().find_map(|(canonical, spec)| {
        (windows(&spec.platforms)
            && (canonical == name || spec.aliases.iter().any(|alias| alias == name)))
        .then_some((canonical.as_str(), spec))
    })
}

fn allowed_options<'a>(spec: &'a CommandSpec, variant: Option<&'a Variant>) -> BTreeSet<&'a str> {
    variant
        .and_then(|variant| variant.options.as_ref())
        .unwrap_or(&spec.options)
        .iter()
        .filter(|option| !spec.windows.remove_options.contains(option))
        .chain(&spec.windows.add_options)
        .map(String::as_str)
        .collect()
}

#[derive(Debug, Default)]
pub struct Args {
    pub command: String,
    pub positional: Vec<String>,
    pub passthrough: Vec<String>,
    flags: BTreeSet<String>,
    options: BTreeMap<String, Vec<String>>,
}

fn option_name(token: &str) -> Option<&str> {
    token.strip_prefix("--").or_else(|| {
        SPEC.options.iter().find_map(|(option, spec)| {
            spec.aliases
                .iter()
                .any(|alias| alias == token)
                .then_some(option.as_str())
        })
    })
}

impl Args {
    pub fn parse(raw: &[String]) -> Result<Self, ArgError> {
        let Some((name, rest)) = raw.split_first() else {
            return Ok(Self {
                command: "help".into(),
                ..Self::default()
            });
        };
        if matches!(name.as_str(), "__session" | "__classify" | "__tray-render") {
            return if rest.is_empty() {
                Ok(Self {
                    command: name.clone(),
                    ..Self::default()
                })
            } else {
                fail(format!("wrong number of arguments for {name}"))
            };
        }
        let command = command_spec(name);
        let mut args = Self {
            command: command
                .map_or(name.as_str(), |(canonical, _)| canonical)
                .into(),
            ..Self::default()
        };
        let mut tokens = rest.iter().peekable();
        while let Some(token) = tokens.next() {
            if token == "--" {
                if command.is_some_and(|(_, spec)| spec.passthrough) {
                    args.passthrough.extend(tokens.cloned());
                } else {
                    args.positional.extend(tokens.cloned());
                }
                break;
            }
            let (option_token, inline) = token
                .split_once('=')
                .map_or((token.as_str(), None), |(option, value)| {
                    (option, Some(value))
                });
            let Some(option) = option_name(option_token) else {
                args.positional.push(token.clone());
                continue;
            };
            let Some(option_spec) = SPEC
                .options
                .get(option)
                .filter(|spec| windows(&spec.platforms))
            else {
                return fail(format!("unknown option --{option}"));
            };
            if option_spec.kind == Kind::Flag {
                if inline.is_some() {
                    return fail(format!("--{option} takes no value"));
                }
                args.flags.insert(option.into());
                continue;
            }
            if !option_spec.repeatable && args.used(option) {
                return fail(format!("repeated option --{option}"));
            }
            if option_spec.kind == Kind::OptionalInlineValue {
                args.flags.insert(option.into());
                if inline.is_none() {
                    continue;
                }
            }
            let value = if let Some(value) = inline {
                value
            } else {
                let Some(next) = tokens.peek().filter(|next| option_name(next).is_none()) else {
                    return fail(format!(
                        "--{option} needs a value (use --{option}=VALUE for a value that looks like an option)"
                    ));
                };
                let value = next.as_str();
                tokens.next();
                value
            };
            if !option_spec.values.is_empty()
                && !option_spec.values.iter().any(|allowed| allowed == value)
            {
                return fail(format!(
                    "--{option} takes {}",
                    option_spec.values.join(" or ")
                ));
            }
            args.options
                .entry(option.into())
                .or_default()
                .push(value.into());
        }
        let Some((_, spec)) = command else {
            return fail(format!("unknown command '{name}'. Run `backstage help`."));
        };
        if !args.has("help") {
            args.validate(name, spec)?;
        }
        Ok(args)
    }

    pub fn has(&self, flag: &str) -> bool {
        self.flags.contains(flag)
    }
    pub fn used(&self, option: &str) -> bool {
        self.has(option) || self.options.contains_key(option)
    }
    pub fn opt(&self, option: &str) -> Option<&str> {
        self.multi(option).last().map(String::as_str)
    }
    pub fn multi(&self, option: &str) -> &[String] {
        self.options.get(option).map_or(&[], Vec::as_slice)
    }
    pub fn pos(&self, index: usize) -> Option<&str> {
        self.positional.get(index).map(String::as_str)
    }
    pub fn int(&self, option: &str) -> Option<i64> {
        self.opt(option)?.parse().ok()
    }
    pub fn double(&self, option: &str) -> Option<f64> {
        self.opt(option)?.parse().ok()
    }

    fn validate(&self, invoked: &str, spec: &CommandSpec) -> Result<(), ArgError> {
        let variant = spec.variants.iter().find(|variant| {
            variant
                .first
                .as_deref()
                .is_some_and(|first| self.pos(0) == Some(first))
                || variant.flag.as_deref().is_some_and(|flag| self.has(flag))
                || variant
                    .option
                    .as_deref()
                    .is_some_and(|option| self.opt(option).is_some())
        });
        let arity = variant.map_or(&spec.positional, |variant| &variant.positional);
        let allowed = allowed_options(spec, variant);
        if self.command == "wait" && self.has("sound") && (self.used("text") || self.used("role")) {
            return fail("--text/--role and --sound can't be combined");
        }
        if self.command == "window" && variant.is_none() {
            return fail(
                "usage: backstage window fill [--window W]  |  backstage window size <w> <h> [--window W]",
            );
        }
        if self.command == "audio" && variant.is_none() && !self.positional.is_empty() {
            return fail(
                "wrong number of arguments for audio. Usage: backstage audio | backstage audio record [-o out.wav] [--seconds N]",
            );
        }
        if let Some(unexpected) = self
            .flags
            .iter()
            .chain(self.options.keys())
            .filter(|option| {
                !allowed.contains(option.as_str()) || !windows(&SPEC.options[*option].platforms)
            })
            .min()
        {
            return fail(format!("--{unexpected} is not an option for {invoked}"));
        }
        if self.positional.len() < arity.min
            || arity.max.is_some_and(|max| self.positional.len() > max)
        {
            return fail(format!(
                "wrong number of arguments for {invoked}. Run backstage help."
            ));
        }
        self.validate_values()?;
        self.validate_command(spec)
    }
}

impl Args {
    fn validate_values(&self) -> Result<(), ArgError> {
        if self.used("pid") && self.used("app") {
            return fail("choose one of --pid and --app");
        }
        if self
            .opt("pid")
            .is_some_and(|value| !value.parse::<u32>().is_ok_and(|pid| pid > 0))
        {
            return fail("--pid needs a positive process ID");
        }
        if self.opt("app") == Some("") {
            return fail("--app needs a name or bundle identifier");
        }
        for name in ["o", "out", "ref"] {
            if self.opt(name) == Some("") {
                return fail(format!("--{name} needs a nonempty value"));
            }
        }
        if let Some(window) = self.opt("window") {
            let valid = match window.strip_prefix('w') {
                Some(reference) => reference.parse::<u64>().is_ok(),
                None => self.int("window").is_some_and(|index| index >= 0),
            };
            if !valid {
                return fail("--window takes a window ref (w1234) or a nonnegative index");
            }
        }
        for name in ["lines", "depth"] {
            if self.used(name) && !self.int(name).is_some_and(|value| value >= 0) {
                return fail(format!("invalid --{name}"));
            }
        }
        if self.used("steps")
            && !self
                .int("steps")
                .is_some_and(|steps| (1..=1000).contains(&steps))
        {
            return fail("--steps must be between 1 and 1000");
        }
        for name in ["dx", "dy"] {
            if self
                .opt(name)
                .is_some_and(|value| value.parse::<i32>().is_err())
            {
                return fail(format!("--{name} must fit in a signed 32-bit integer"));
            }
        }
        for name in ["since", "min-db", "timeout", "scale"] {
            if self.used(name)
                && !self.double(name).is_some_and(|value| {
                    value.is_finite()
                        && match name {
                            "scale" => value > 0.0,
                            "timeout" if self.command == "launch" => {
                                value >= 0.0 && value < i64::MAX as f64
                            }
                            "timeout" => value >= 0.0,
                            _ => true,
                        }
                })
            {
                return fail(format!("invalid --{name}"));
            }
        }
        if self.used("o") && self.used("out") {
            return fail("supply one output path");
        }
        if matches!(self.command.as_str(), "click" | "hover" | "drag" | "scroll")
            && !self.used("ref")
        {
            let scale = self.double("scale").unwrap_or(1.0);
            if !self.positional.iter().all(|value| {
                value
                    .parse::<f64>()
                    .is_ok_and(|number| (number / scale).is_finite())
            }) {
                return fail("coordinates must be finite numbers at the selected scale");
            }
        }
        Ok(())
    }

    fn validate_command(&self, spec: &CommandSpec) -> Result<(), ArgError> {
        if let Some(display) = self.opt("display") {
            let supports_new = matches!(self.command.as_str(), "launch" | "move");
            if !(display
                .parse::<u8>()
                .is_ok_and(|slot| (1..=8).contains(&slot))
                || (supports_new && display == "new"))
            {
                let values = if supports_new {
                    "(1-8) or new"
                } else {
                    "(1-8)"
                };
                return fail(format!("--display takes a display number {values}"));
            }
        }
        match self.command.as_str() {
            "move" if !self.used("display") => return fail("move needs --display N (or new)"),
            "close-display"
                if !self
                    .pos(0)
                    .and_then(|slot| slot.parse::<u8>().ok())
                    .is_some_and(|slot| (1..=8).contains(&slot)) =>
            {
                return fail(
                    "usage: backstage close-display N [--force]  (N: a display number from `backstage status`)",
                );
            }
            "show" if self.pos(0).is_some() && (self.used("pid") || self.used("app")) => {
                return fail("give either a target or --pid/--app, not both");
            }
            "wait"
                if !self.has("sound")
                    && self.pos(0).is_none()
                    && !self.used("text")
                    && !self.used("role") =>
            {
                return fail("wait needs --text and/or --role");
            }
            "launch" => {
                if self.has("audio") && self.has("inaudible") {
                    return fail("--audio and --inaudible exclude each other");
                }
                if self.multi("env").iter().any(|entry| {
                    !entry
                        .split_once('=')
                        .is_some_and(|(name, _)| !name.is_empty())
                }) {
                    return fail("--env needs NAME=value");
                }
                if self
                    .opt("mode")
                    .is_some_and(|mode| !matches!(mode, "display" | "isolated"))
                {
                    return fail("--mode takes display or isolated");
                }
                if self.opt("mode") == Some("isolated") && self.used("display") {
                    return fail("--display requires display mode");
                }
            }
            "screenshot" => {
                if self.used("display") && !self.has("full") {
                    return fail(
                        "--display goes with --full (an app's screenshot is taken on its own display)",
                    );
                }
                if self.used("mode") && !self.has("full") {
                    return fail("--mode goes with --full");
                }
                if self.has("full")
                    && ["app", "pid", "window"]
                        .iter()
                        .any(|option| self.used(option))
                {
                    return fail(
                        "--full captures all of your session's apps over the whole display and takes no app or window selector",
                    );
                }
                if self.opt("mode").is_some_and(|mode| mode != "isolated") {
                    return fail("--mode takes isolated for a full screenshot");
                }
                if self.used("display") && self.used("mode") {
                    return fail("choose one of --display and --mode");
                }
            }
            "window" if self.pos(0) == Some("size") => {
                if !self.positional[1..].iter().all(|value| {
                    value.parse::<f64>().is_ok_and(|dimension| {
                        dimension >= 1.0 && dimension.round() < i64::MAX as f64
                    })
                }) {
                    return fail("window size needs a width and height in points (at least 1)");
                }
            }
            "audio" if self.used("seconds") => {
                if !self
                    .double("seconds")
                    .is_some_and(|seconds| seconds > 0.0 && seconds <= 15.0)
                {
                    return fail(
                        "invalid --seconds: give 0 < N <= 15 (the daemon keeps the last 15 s)",
                    );
                }
            }
            "install" if self.has("host-rule") && !self.has("codex") => {
                return fail("--host-rule requires --codex");
            }
            "hook" => {
                if !spec
                    .subcommands
                    .contains_key(self.pos(0).unwrap_or_default())
                {
                    return fail("usage: backstage hook pre-tool-use [--json --host HOST]");
                }
                if self.has("json") != self.used("host") {
                    return fail("--json and --host must be supplied together");
                }
                if self.opt("host").is_some_and(|host| {
                    !matches!(
                        host,
                        "claude"
                            | "codex"
                            | "grok"
                            | "grok-app"
                            | "antigravity"
                            | "copilot"
                            | "kiro"
                            | "vibe"
                            | "qwen"
                            | "kimi"
                    )
                }) {
                    return fail("unknown hook host");
                }
            }
            "settings" => {
                if let Some(setting) = self.pos(0) {
                    let Some(values) = spec
                        .windows
                        .add_subcommands
                        .get(setting)
                        .or_else(|| spec.subcommands.get(setting))
                    else {
                        return fail(format!("unknown setting '{setting}'"));
                    };
                    let accepted = match (setting, self.pos(1)) {
                        ("auto-send", None) => true,
                        (_, None) => false,
                        ("mode", Some(value)) => value.parse::<Mode>().is_ok(),
                        (_, Some(value)) if values.as_slice() == ["on", "off"] => {
                            parse_switch(value).is_some()
                        }
                        (_, Some(value)) => values
                            .iter()
                            .any(|allowed| allowed == value || allowed.starts_with('<')),
                    };
                    if !accepted {
                        return fail(format!(
                            "usage: backstage settings {setting} {}",
                            values.join("|")
                        ));
                    }
                    if setting != "auto-send" && self.pos(2).is_some() {
                        return fail("wrong number of arguments for settings");
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub fn help(command: Option<&str>) -> String {
    let mut output =
        String::from("Backstage for Windows\n\nUsage: backstage <command> [options]\n");
    if command.is_none() || command == Some("help") {
        output.push_str("\nRun backstage <command> --help for command options.\n\n");
        for (name, spec) in &SPEC.commands {
            if windows(&spec.platforms) {
                output.push_str(&format!("  {name:<15} {}\n", spec.description));
            }
        }
        return output;
    }

    if let Some((name, spec)) = command.and_then(command_spec) {
        output.push_str(&format!("\n{name}   {}\n", spec.description));
        if !spec.aliases.is_empty() {
            output.push_str(&format!("Aliases: {}\n", spec.aliases.join(", ")));
        }
        for (subcommand, values) in spec.subcommands.iter().chain(&spec.windows.add_subcommands) {
            output.push_str(&format!(
                "  backstage {name} {subcommand} {}\n",
                values.join("|")
            ));
        }
        let mut options = allowed_options(spec, None);
        for variant in &spec.variants {
            options.extend(allowed_options(spec, Some(variant)));
            if let Some(first) = &variant.first {
                output.push_str(&format!("  backstage {name} {first}\n"));
            }
        }
        for name in options {
            let option = &SPEC.options[name];
            if windows(&option.platforms) {
                let value = match option.kind {
                    Kind::Flag => String::new(),
                    Kind::Value => " VALUE".into(),
                    Kind::OptionalInlineValue => format!("[={}]", option.values.join("|")),
                };
                output.push_str(&format!("  --{name}{value}\n"));
            }
        }
        if spec.passthrough {
            output.push_str("  -- ARG...    Pass arguments to the app\n");
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(tokens: &[&str]) -> Result<Args, ArgError> {
        Args::parse(
            &tokens
                .iter()
                .map(|token| (*token).to_owned())
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn forwards_launch_arguments_after_separator() {
        let args = parse(&[
            "open",
            "App.exe",
            "--env",
            "NAME=first",
            "--env=NAME=second",
            "--strict=windows",
            "--",
            "--env",
            "-h",
            "",
        ])
        .unwrap();
        assert_eq!(args.command, "launch");
        assert_eq!(args.positional, ["App.exe"]);
        assert_eq!(args.passthrough, ["--env", "-h", ""]);
        assert_eq!(args.multi("env"), ["NAME=first", "NAME=second"]);
        assert!(args.has("strict"));
        assert_eq!(args.opt("strict"), Some("windows"));
        assert!(!args.has("help"));
    }

    #[test]
    fn bare_strict_does_not_take_the_launch_target() {
        let args = parse(&["launch", "--strict", "App.exe"]).unwrap();
        assert!(args.has("strict"));
        assert_eq!(args.opt("strict"), None);
        assert_eq!(args.pos(0), Some("App.exe"));
    }
}
