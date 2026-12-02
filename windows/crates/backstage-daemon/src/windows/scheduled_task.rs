use std::{
    env, io,
    io::Write,
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
};

use backstage_ipc::{current_user_sid, daemon_task_name};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::platform::system_directory;

pub(super) fn start(home: &Path, default_home: bool) -> io::Result<()> {
    let name = daemon_task_name(home, default_home)?;
    let result = scheduler()?.args(["/Run", "/TN", &name]).status()?;
    if result.success() {
        Ok(())
    } else {
        Err(io::Error::other(
            "could not start the interactive Backstage task. Start Backstage once from the signed-in desktop",
        ))
    }
}

pub(super) fn register(home: &Path, default_home: bool) -> io::Result<()> {
    let name = daemon_task_name(home, default_home)?;
    let sid = current_user_sid()?;
    let executable = env::current_exe()?;
    let executable = executable
        .to_str()
        .ok_or_else(|| io::Error::other("daemon path is not valid Unicode"))?;
    let arguments = if default_home {
        "--scheduled".to_owned()
    } else {
        let home = home
            .to_str()
            .ok_or_else(|| io::Error::other("Backstage home is not valid Unicode"))?;
        // Double trailing separators to avoid escaping the closing quote.
        let end = home.chars().rev().take_while(|ch| *ch == '\\').count();
        format!("--scheduled --home \"{home}{}\"", "\\".repeat(end))
    };
    let xml = task_xml(&sid, executable, &arguments);
    let mut file = tempfile::NamedTempFile::new_in(home)?;
    file.write_all(xml.as_bytes())?;
    file.flush()?;
    let mut command = scheduler()?;
    command
        .args(["/Create", "/TN", &name, "/XML"])
        .arg(file.path())
        .arg("/F");
    let result = command.status()?;
    if result.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "could not register the interactive Backstage task ({result})"
        )))
    }
}

fn scheduler() -> io::Result<Command> {
    let mut command = Command::new(system_directory()?.join("schtasks.exe"));
    command
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

fn task_xml(sid: &str, executable: &str, args: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<Task version="1.4" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Principals>
    <Principal id="Backstage">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
  </Settings>
  <Actions Context="Backstage">
    <Exec><Command>{}</Command><Arguments>{}</Arguments></Exec>
  </Actions>
</Task>"#,
        escape(executable),
        escape(args)
    )
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
