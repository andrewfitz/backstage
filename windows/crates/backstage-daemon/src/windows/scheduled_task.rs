use std::{
    env, io,
    io::{Read, Write},
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
};

use backstage_ipc::{current_user_sid, daemon_task_name};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::platform::system_directory;

const MAX_SCHEDULER_STDERR: usize = 4096;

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
    let xml = write_task_definition(home, &task_xml(&sid, executable, &arguments))?;
    let mut child = scheduler()?
        .args(["/Create", "/TN", &name, "/XML"])
        .arg(&xml)
        .arg("/F")
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr = scheduler_diagnostic(child.stderr.take().expect("scheduler stderr pipe"));
    let result = child.wait()?;
    let stderr = stderr?;
    if result.success() {
        Ok(())
    } else {
        let mut message = format!("could not register the interactive Backstage task ({result})");
        if !stderr.is_empty() {
            message.push_str(": ");
            message.push_str(&stderr);
        }
        Err(io::Error::other(message))
    }
}

fn write_task_definition(home: &Path, xml: &str) -> io::Result<tempfile::TempPath> {
    let bytes: Vec<_> = std::iter::once(0xfeffu16)
        .chain(xml.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut file = tempfile::NamedTempFile::new_in(home)?;
    file.write_all(&bytes)?;
    file.flush()?;
    // schtasks opens the file without sharing writes. Keep ownership of its
    // temporary path and close the read/write handle before starting it.
    Ok(file.into_temp_path())
}

fn scheduler_diagnostic(mut stderr: impl Read) -> io::Result<String> {
    let mut captured = Vec::new();
    (&mut stderr)
        .take((MAX_SCHEDULER_STDERR + 1) as u64)
        .read_to_end(&mut captured)?;
    // Drain beyond the log limit so the native scheduler can finish writing.
    io::copy(&mut stderr, &mut io::sink())?;
    let truncated = captured.len() > MAX_SCHEDULER_STDERR;
    captured.truncate(MAX_SCHEDULER_STDERR);
    let text = if let Some(wide) = captured.strip_prefix(&[0xff, 0xfe]) {
        let units: Vec<_> = wide
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(&captured).into_owned()
    };
    let mut text = text.trim().to_owned();
    if truncated {
        text.push_str(" [truncated]");
    }
    Ok(text)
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
        r#"<?xml version="1.0" encoding="UTF-16"?>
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};

    #[test]
    fn task_definition_has_matching_utf16_bytes_and_closes_writer() {
        let home = tempfile::tempdir().unwrap();
        let xml = task_xml(
            "S-1-5-21-1-2-3-4",
            r"C:\試験 🚀\backstage-tray.exe",
            "--scheduled",
        );
        let path = write_task_definition(home.path(), &xml).unwrap();
        let target = path.to_path_buf();

        let mut bytes = Vec::new();
        OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .expect("an exclusive reader can reopen the task definition")
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(&bytes[..4], &[0xff, 0xfe, b'<', 0]);
        assert_eq!(bytes.len() % 2, 0);
        let units: Vec<_> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        let document = String::from_utf16(&units).unwrap();
        assert!(document.starts_with(r#"<?xml version="1.0" encoding="UTF-16"?>"#));
        assert_eq!(document, xml);

        drop(path);
        assert!(
            !target.exists(),
            "the owned temporary path cleans up after use"
        );
    }

    #[test]
    fn retains_a_bounded_scheduler_error() {
        let message = b"ERROR: unable to switch the encoding.\r\n";
        assert_eq!(
            scheduler_diagnostic(message.as_slice()).unwrap(),
            "ERROR: unable to switch the encoding."
        );
        let noisy = vec![b'a'; MAX_SCHEDULER_STDERR + 512];
        let captured = scheduler_diagnostic(noisy.as_slice()).unwrap();
        assert_eq!(
            captured,
            format!("{} [truncated]", "a".repeat(MAX_SCHEDULER_STDERR))
        );
    }
}
