use std::path::Path;

use backstage_backend::{BackendError, BackendResult};
use backstage_core::{
    args::Args,
    settings::{AutoSendRule, AutoSendTarget, Settings, parse_switch, run_local},
};
use chrono::{Local, NaiveTime, TimeZone};
use serde_json::{Value, json};

use crate::{Daemon, error, lock_error};

impl Daemon {
    pub(crate) fn settings_command(&self, args: &Args, cwd: &Path) -> BackendResult<Value> {
        if let Some(settings) =
            run_local(args, &self.settings_path(), self.default_home).map_err(error)?
        {
            return self.settings_result(&settings);
        }
        let action = args.pos(0).unwrap_or_default();
        let value = args.pos(1).unwrap_or_default();
        match action {
            "start-at-login" => self.start_at_login(parse_switch(value).ok_or_else(|| {
                BackendError::new("usage: backstage settings start-at-login on|off")
            })?),
            "auto-send" => match value {
                "" | "list" => self.settings_result(&self.load_settings()?),
                "add" | "remove" => self.settings_auto_send(args, cwd, value == "add"),
                _ => Err(BackendError::new(
                    "usage: backstage settings auto-send add|remove|list",
                )),
            },
            _ => Err(BackendError::new("unknown Backstage setting")),
        }
    }

    pub(crate) fn start_at_login(&self, enabled: bool) -> BackendResult<Value> {
        if !self.default_home {
            return Err(BackendError::new(
                "Start at Login is for the default Backstage home",
            ));
        }
        let _mutation = self.mutation.lock().map_err(lock_error)?;
        let path = self.settings_path();
        let updated = Settings::update(&path, |settings| {
            self.platform
                .set_start_at_login(enabled)
                .map_err(std::io::Error::other)?;
            settings.start_at_login = Some(enabled);
            Ok(())
        });
        match updated {
            Ok(settings) => self.settings_result(&settings),
            Err(failure) => {
                let previous = Settings::load(&path)
                    .ok()
                    .and_then(|settings| settings.start_at_login)
                    .unwrap_or(false);
                let _ = self.platform.set_start_at_login(previous);
                Err(error(failure))
            }
        }
    }

    pub(crate) fn update_settings(
        &self,
        change: impl FnOnce(&mut Settings),
    ) -> BackendResult<Value> {
        let settings = Settings::update(&self.settings_path(), |settings| {
            change(settings);
            Ok(())
        })
        .map_err(error)?;
        self.settings_result(&settings)
    }

    pub(crate) fn settings_values(&self, settings: &Settings) -> Value {
        backstage_core::settings::status_values(settings, self.default_home)
    }

    fn settings_result(&self, settings: &Settings) -> BackendResult<Value> {
        let mut result = self.settings_values(settings);
        result["ok"] = json!(true);
        result["file"] = json!(self.settings_path());
        result["daemon"] = json!(std::process::id());
        Ok(result)
    }

    fn settings_auto_send(&self, args: &Args, cwd: &Path, add: bool) -> BackendResult<Value> {
        let input = args.pos(2).ok_or_else(|| {
            BackendError::new("auto-send needs an executable path or AppUserModelID")
        })?;
        let confirmed = args.has("confirm");
        let resolved = self
            .platform
            .auto_send_target(input, cwd, confirmed || !add);
        let target = if add { Some(resolved?) } else { resolved.ok() };
        let original = cwd.join(input);
        let now = Local::now();
        let now_epoch = now.timestamp() as u64;
        let expires_at = if add {
            expiration(args.opt("for"), args.opt("until"), now)?
        } else {
            None
        };
        let mut response = self.update_settings(|settings| {
            settings.auto_send.retain(|rule| {
                let raw_match = match &rule.target {
                    AutoSendTarget::Exe(path) => {
                        let configured = path.to_string_lossy();
                        let configured = configured.strip_prefix(r"\\?\").unwrap_or(&configured);
                        let original = original.to_string_lossy();
                        configured.eq_ignore_ascii_case(&original)
                    }
                    AutoSendTarget::Aumid(aumid) => aumid == input,
                };
                !target
                    .as_ref()
                    .is_some_and(|target| same_target(&rule.target, target))
                    && (add || !raw_match)
                    && rule.expires_at.is_none_or(|expiry| expiry > now_epoch)
            });
            if let Some(target) = target.filter(|_| add) {
                settings.auto_send.push(AutoSendRule {
                    target,
                    expires_at,
                    confirmed,
                    relaunch: !args.has("as-is"),
                });
            }
        })?;
        if add && !args.has("as-is") {
            response["note"] =
                json!("Windows auto-send moves the existing window and keeps its process running.");
        }
        Ok(response)
    }
}

fn same_target(lhs: &AutoSendTarget, rhs: &AutoSendTarget) -> bool {
    match (lhs, rhs) {
        (AutoSendTarget::Exe(lhs), AutoSendTarget::Exe(rhs)) => {
            lhs.as_os_str().eq_ignore_ascii_case(rhs.as_os_str())
        }
        (AutoSendTarget::Aumid(lhs), AutoSendTarget::Aumid(rhs)) => lhs == rhs,
        _ => false,
    }
}

fn expiration(
    duration: Option<&str>,
    until: Option<&str>,
    now: chrono::DateTime<Local>,
) -> BackendResult<Option<u64>> {
    match (duration, until) {
        (Some(_), Some(_)) => Err(BackendError::new("use either --for or --until")),
        (Some(duration), None) => {
            let unit = duration.chars().last().unwrap_or_default();
            let multiplier = match unit {
                'm' => 60,
                'h' => 3600,
                'd' => 86400,
                _ => 0,
            };
            let amount = duration
                .strip_suffix(unit)
                .and_then(|amount| amount.parse::<u64>().ok());
            let expiry = amount
                .and_then(|amount| amount.checked_mul(multiplier))
                .filter(|seconds| *seconds > 0)
                .and_then(|seconds| (now.timestamp() as u64).checked_add(seconds))
                .ok_or_else(|| {
                    BackendError::new("--for needs a positive duration, such as 30m or 2h")
                })?;
            Ok(Some(expiry))
        }
        (None, Some(until)) => {
            let mut day = now.date_naive();
            let time = if until.eq_ignore_ascii_case("tomorrow") {
                day = day
                    .succ_opt()
                    .ok_or_else(|| BackendError::new("date is out of range"))?;
                NaiveTime::MIN
            } else {
                NaiveTime::parse_from_str(until, "%H:%M").map_err(|_| {
                    BackendError::new("--until needs a local HH:MM time or tomorrow")
                })?
            };
            let local = |day: chrono::NaiveDate| {
                Local
                    .from_local_datetime(&day.and_time(time))
                    .earliest()
                    .ok_or_else(|| BackendError::new("this local time is unavailable"))
            };
            let mut expiry = local(day)?;
            if expiry <= now {
                expiry = local(
                    day.succ_opt()
                        .ok_or_else(|| BackendError::new("date is out of range"))?,
                )?;
            }
            Ok(Some(expiry.timestamp() as u64))
        }
        (None, None) => Ok(None),
    }
}
