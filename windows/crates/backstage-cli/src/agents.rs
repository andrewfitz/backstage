use crate::{CliResult, offline::backstage_home, write_json};
use backstage_agents::{
    Agent, SKILL, install, read_classifier_fixture, read_hook_input, run_hook, uninstall,
};
use backstage_core::args::Args;
use std::{
    env,
    io::{self, Write},
    path::PathBuf,
};

pub fn local_command(args: &Args) -> CliResult<i32> {
    match args.command.as_str() {
        "skill" => {
            io::stdout().write_all(SKILL.as_bytes())?;
        }
        "hook" => {
            let host = args.opt("host").map(str::parse).transpose()?;
            let input = read_hook_input(io::stdin().lock());
            let reply = run_hook(&input, host);
            if let Some(output) = reply.stdout {
                io::stdout().write_all(output.as_bytes())?;
            }
            if let Some(output) = reply.stderr {
                io::stderr().write_all(output.as_bytes())?;
            }
            return Ok(reply.status);
        }
        "__classify" => {
            let input = read_hook_input(io::stdin().lock());
            write_json(&read_classifier_fixture(&input)?)?;
        }
        "install" | "uninstall" => {
            let profile = env::var_os("USERPROFILE")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .ok_or("USERPROFILE is unavailable")?;
            if !profile.is_absolute() {
                return Err("USERPROFILE must be an absolute path".into());
            }
            let state = backstage_home()?.path;
            let agents = [
                ("claude", Agent::Claude),
                ("codex", Agent::Codex),
                ("grok", Agent::Grok),
                ("opencode", Agent::OpenCode),
            ]
            .into_iter()
            .filter_map(|(flag, agent)| args.has(flag).then_some(agent))
            .collect::<Vec<_>>();
            let result = if args.command == "install" {
                install(
                    &profile,
                    &state,
                    &env::current_exe()?,
                    &agents,
                    args.has("hooks"),
                    args.has("host-rule"),
                )?
            } else {
                uninstall(&profile, &state, &agents)?
            };
            write_json(&result)?;
        }
        _ => unreachable!("only offline agent commands are dispatched here"),
    }
    Ok(0)
}
