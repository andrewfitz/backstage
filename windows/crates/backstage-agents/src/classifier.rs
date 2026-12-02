//! Static, best-effort checks for commands that open windows on the user's desktop.

mod lexer;

use base64::{Engine, engine::general_purpose::STANDARD};
use lexer::{Fragment, Word, words};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Shell {
    Cmd,
    PowerShell,
    Posix,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Executable {
    Console,
    Gui,
    InstalledBackstage,
}

const MAX_DEPTH: usize = 3;

/// Returns a reason to deny the command, or `None` to let the shell handle it.
pub fn classify(
    command: &str,
    shell: Option<Shell>,
    resolve: &impl Fn(&str, Shell) -> Option<Executable>,
) -> Option<String> {
    if let Some(shell) = shell {
        return classify_script(command, shell, resolve, 0);
    }
    [Shell::PowerShell, Shell::Cmd, Shell::Posix]
        .into_iter()
        .find_map(|shell| classify_script(command, shell, resolve, 0))
}

/// A process argv is already split. Only an explicit interpreter runs shell text in it.
pub fn classify_argv(
    argv: &[&str],
    resolve: &impl Fn(&str, Shell) -> Option<Executable>,
) -> Option<String> {
    let words: Vec<_> = argv
        .iter()
        .map(|arg| Word {
            value: (*arg).to_owned(),
            raw: "",
            quoted: false,
        })
        .collect();
    let (program, args) = words.split_first()?;
    if let Some((script, shell)) = nested_program(&program_name(&program.value), args) {
        return classify_script(&script, shell, resolve, 0);
    }
    classify_program(&words, Shell::Cmd, resolve, 0)
}

fn classify_script(
    command: &str,
    shell: Shell,
    resolve: &impl Fn(&str, Shell) -> Option<Executable>,
    depth: usize,
) -> Option<String> {
    let parsed = lexer::parse(command, shell);
    for fragment in parsed.fragments {
        match fragment {
            Fragment::Launch {
                target,
                command_line,
            } => {
                let console = target.is_some_and(|target| {
                    if command_line {
                        words(&target, Shell::Cmd)
                            .first()
                            .is_some_and(|word| is_console(resolve(&word.value, shell)))
                    } else {
                        is_console(resolve(&target, shell))
                    }
                });
                if !console {
                    return Some("This process or shell method can open a window".into());
                }
            }
            Fragment::Code(script, shell) if depth < MAX_DEPTH => {
                if let Some(reason) = classify_script(script, shell, resolve, depth + 1) {
                    return Some(reason);
                }
            }
            Fragment::Code(_, _) => {}
        }
    }
    for segment in parsed.commands {
        let mut words = segment.as_slice();
        let mut show = false;
        let mut explicit_invocation = false;
        while let Some(first) = words.first() {
            if assignment(&first.value) {
                show |= first.value == "BACKSTAGE_SHOW=1";
                words = &words[1..];
            } else if shell == Shell::Posix && !first.quoted {
                match first.value.as_str() {
                    "if" | "elif" | "then" | "else" | "do" | "while" | "until" | "!" => {
                        words = &words[1..];
                    }
                    "env" | "exec" | "nohup" | "command" | "time" => {
                        if first.value == "command"
                            && words
                                .get(1)
                                .is_some_and(|word| matches!(word.value.as_str(), "-v" | "-V"))
                        {
                            break;
                        }
                        words = &words[1..];
                        while words
                            .first()
                            .is_some_and(|word| word.value.starts_with('-'))
                        {
                            words = &words[1..];
                        }
                    }
                    _ => break,
                }
            } else if shell == Shell::PowerShell && matches!(first.raw, "." | "&") {
                explicit_invocation = true;
                words = &words[1..];
            } else if shell == Shell::Cmd && !first.quoted {
                match first
                    .value
                    .trim_start_matches('@')
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "call" | "else" => words = &words[1..],
                    "for" => {
                        words = after_word(words, "do").unwrap_or_default();
                    }
                    "if" => words = cmd_condition(words),
                    _ => break,
                }
            } else {
                break;
            }
        }
        // Without the call operator, an ordinary quoted expression in PowerShell
        // yields text. Preserve the contract's direct-document and URL checks.
        if shell == Shell::PowerShell
            && !explicit_invocation
            && words.first().is_some_and(|word| {
                word.raw.starts_with(['\'', '"']) && !document(&word.value) && !url(&word.value)
            })
        {
            continue;
        }
        if !show && let Some(reason) = classify_program(words, shell, resolve, depth) {
            return Some(reason);
        }
    }
    None
}

fn assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.bytes();
    chars
        .next()
        .is_some_and(|first| first == b'_' || first.is_ascii_alphabetic())
        && chars.all(|part| part == b'_' || part.is_ascii_alphanumeric())
}

fn after_word<'a, 's>(words: &'a [Word<'s>], target: &str) -> Option<&'a [Word<'s>]> {
    let index = words
        .iter()
        .position(|word| !word.quoted && word.value.eq_ignore_ascii_case(target))?;
    Some(&words[index + 1..])
}

fn cmd_condition<'a, 's>(words: &'a [Word<'s>]) -> &'a [Word<'s>] {
    let mut condition = &words[1..];
    while condition.first().is_some_and(|word| {
        word.value.eq_ignore_ascii_case("not") || word.value.eq_ignore_ascii_case("/i")
    }) {
        condition = &condition[1..];
    }
    let Some(first) = condition.first() else {
        return &[];
    };
    match first.value.to_ascii_lowercase().as_str() {
        "exist" | "defined" | "errorlevel" | "cmdextversion" => {
            condition.get(2..).unwrap_or_default()
        }
        comparison if comparison.contains("==") => &condition[1..],
        _ => condition.get(3..).unwrap_or_default(),
    }
}

fn classify_program(
    words: &[Word<'_>],
    shell: Shell,
    resolve: &impl Fn(&str, Shell) -> Option<Executable>,
    depth: usize,
) -> Option<String> {
    let (program, args) = words.split_first()?;
    let path = if shell == Shell::Cmd && !program.raw.is_empty() {
        program.value.trim_start_matches('@')
    } else {
        &program.value
    };
    let name = program_name(path);
    let has = |flag: &str| args.iter().any(|arg| arg.value.eq_ignore_ascii_case(flag));
    match name.as_str() {
        "start"
            if shell != Shell::PowerShell
                || args
                    .iter()
                    .any(|arg| arg.value == "/b" || arg.value == "/B") =>
        {
            let (background, target) = cmd_start(args);
            if background && target.is_some_and(|target| is_console(resolve(target, shell))) {
                return None;
            }
            return Some("`start` can open a window on the user's screen".into());
        }
        "start-process" | "start" | "saps" if shell != Shell::Posix => {
            let (no_new_window, target) = ps_start(args);
            if no_new_window && target.is_some_and(|target| is_console(resolve(target, shell))) {
                return None;
            }
            return Some("`Start-Process` can open a window on the user's screen".into());
        }
        "invoke-item" | "ii" if shell != Shell::Posix => {
            return Some("`Invoke-Item` opens a file or app on the user's screen".into());
        }
        "explorer" | "mshta" | "wt" | "control" | "mmc" => {
            return Some(format!("`{name}` can open a window on the user's screen"));
        }
        "rundll32" => {
            return link_launcher(args).then(|| {
                "This `rundll32` invocation opens a file or URL on the user's screen".into()
            });
        }
        _ => {}
    }
    if shell != Shell::Posix && (document(path) || url(path)) {
        return Some("Running a file or URL directly can open its app on the user's screen".into());
    }
    if depth < MAX_DEPTH
        && let Some((script, inner)) = nested_program(&name, args)
    {
        return classify_script(&script, inner, resolve, depth + 1);
    }
    match resolve(path, shell) {
        Some(Executable::Gui) => {
            let quiet = match name.as_str() {
                "msiexec" => has("/qn"),
                "regsvr32" => has("/s"),
                "chrome" | "msedge" | "chromium" | "godot" | "soffice" => {
                    args.iter().any(|arg| arg.value == "--headless")
                }
                "unity" => has("-batchmode") && has("-nographics"),
                "devenv" => has("/build"),
                _ => false,
            };
            (!quiet).then(|| {
                "Running a GUI executable directly opens its windows on the user's screen".into()
            })
        }
        Some(Executable::Console | Executable::InstalledBackstage) | None => None,
    }
}

pub(super) fn program_name(path: &str) -> String {
    let base = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    if let Some((stem, "exe" | "com")) = base.rsplit_once('.') {
        stem.to_owned()
    } else {
        base
    }
}

fn is_console(executable: Option<Executable>) -> bool {
    executable == Some(Executable::Console)
}

fn cmd_start<'a>(args: &'a [Word<'_>]) -> (bool, Option<&'a str>) {
    let mut background = false;
    let mut title_seen = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if !title_seen && arg.raw.starts_with('"') {
            title_seen = true;
            continue;
        }
        match arg.value.to_ascii_lowercase().as_str() {
            "/b" => background = true,
            "/d" | "/machine" | "/node" | "/affinity" => {
                args.next();
            }
            "/i" | "/min" | "/max" | "/separate" | "/shared" | "/low" | "/normal" | "/high"
            | "/realtime" | "/abovenormal" | "/belownormal" | "/wait" => {}
            _ => return (background, Some(&arg.value)),
        }
    }
    (background, None)
}

fn ps_start<'a>(args: &'a [Word<'_>]) -> (bool, Option<&'a str>) {
    let mut no_new_window = false;
    let mut target = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let lower = arg.value.to_ascii_lowercase();
        let (flag, inline) = lower.split_once(':').unwrap_or((&lower, ""));
        match flag {
            "-nonewwindow" => no_new_window = inline.is_empty() || inline == "$true",
            "-filepath" if inline.is_empty() => {
                target = args.next().map(|word| word.value.as_str())
            }
            "-filepath" => target = arg.value.split_once(':').map(|(_, value)| value),
            "-argumentlist"
            | "-args"
            | "-workingdirectory"
            | "-verb"
            | "-credential"
            | "-windowstyle"
            | "-redirectstandardinput"
            | "-redirectstandardoutput"
            | "-redirectstandarderror"
            | "-environment"
                if inline.is_empty() =>
            {
                args.next();
            }
            _ if !flag.starts_with('-') && target.is_none() => target = Some(&arg.value),
            _ => {}
        }
    }
    (no_new_window, target)
}

fn link_launcher(args: &[Word<'_>]) -> bool {
    let mut args = args.iter().map(|word| word.value.as_str());
    let Some(first) = args.next() else {
        return false;
    };
    let (dll, export) = match first.split_once(',') {
        Some((dll, export)) if export.trim().is_empty() => (dll, args.next().unwrap_or("")),
        Some(pair) => pair,
        None => match args.next().and_then(|arg| arg.strip_prefix(',')) {
            Some("") => (first, args.next().unwrap_or("")),
            Some(export) => (first, export),
            None => return false,
        },
    };
    let dll = dll.trim().rsplit(['/', '\\']).next().unwrap_or(dll);
    let export = export.trim().to_ascii_lowercase();
    match dll.to_ascii_lowercase().as_str() {
        "url.dll" => matches!(
            export.as_str(),
            "fileprotocolhandler" | "openurl" | "openurla" | "openurlw"
        ),
        "shell32.dll" => matches!(
            export.as_str(),
            "shellexec_rundll"
                | "shellexec_rundlla"
                | "shellexec_rundllw"
                | "openas_rundll"
                | "openas_rundlla"
                | "openas_rundllw"
        ),
        _ => false,
    }
}

fn document(path: &str) -> bool {
    let Some((_, extension)) = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .rsplit_once('.')
    else {
        return false;
    };
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "msc"
            | "cpl"
            | "lnk"
            | "url"
            | "website"
            | "pdf"
            | "htm"
            | "html"
            | "mht"
            | "xml"
            | "txt"
            | "rtf"
            | "md"
            | "csv"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "odt"
            | "ods"
            | "odp"
            | "png"
            | "jpeg"
            | "jpg"
            | "gif"
            | "webp"
            | "bmp"
            | "ico"
            | "tiff"
            | "svg"
            | "mp3"
            | "wav"
            | "mp4"
            | "mkv"
            | "mov"
            | "avi"
            | "zip"
            | "7z"
            | "rar"
            | "msi"
            | "msix"
            | "appinstaller"
    )
}

fn url(path: &str) -> bool {
    let Some((scheme, _)) = path.split_once(':') else {
        return false;
    };
    scheme.len() > 1
        && scheme.as_bytes()[0].is_ascii_alphabetic()
        && scheme
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'+' | b'-'))
}

fn nested_program(name: &str, args: &[Word<'_>]) -> Option<(String, Shell)> {
    let lower = |word: &Word<'_>| word.value.to_ascii_lowercase();
    match name {
        "cmd" => {
            let index = args
                .iter()
                .position(|arg| matches!(lower(arg).as_str(), "/c" | "/k" | "//c" | "//k"))?;
            let body = args.get(index + 1..)?;
            let first = body.first()?;
            let last = body.last()?;
            if first.raw.starts_with("\"\"") && last.raw.ends_with('"') {
                let mut parts: Vec<&str> = body.iter().map(|arg| arg.raw).collect();
                parts[0] = &first.raw[1..];
                let last_part = parts.last_mut()?;
                *last_part = last_part.strip_suffix('"').unwrap_or(last_part);
                Some((parts.join(" "), Shell::Cmd))
            } else {
                Some((script_text(body), Shell::Cmd))
            }
        }
        "powershell" | "pwsh" => {
            let index = args.iter().position(|arg| {
                matches!(
                    lower(arg).as_str(),
                    "-c" | "-command" | "-e" | "-ec" | "-enc" | "-encodedcommand" | "-f" | "-file"
                )
            })?;
            match lower(&args[index]).as_str() {
                "-f" | "-file" => None,
                "-c" | "-command" => Some((script_text(args.get(index + 1..)?), Shell::PowerShell)),
                _ => decode_powershell(&args.get(index + 1)?.value)
                    .map(|script| (script, Shell::PowerShell)),
            }
        }
        "iex" | "invoke-expression" => {
            let body = if args
                .first()
                .is_some_and(|arg| arg.value.eq_ignore_ascii_case("-command"))
            {
                &args[1..]
            } else {
                args
            };
            let command = body.first()?;
            command
                .quoted
                .then(|| (command.value.clone(), Shell::PowerShell))
        }
        "bash" | "sh" | "zsh" | "dash" | "ksh" => {
            let index = args
                .iter()
                .take_while(|arg| arg.value.starts_with('-') && arg.value != "--")
                .position(|arg| !arg.value.starts_with("--") && arg.value[1..].contains('c'))?;
            Some((args.get(index + 1)?.value.clone(), Shell::Posix))
        }
        _ => None,
    }
}

fn script_text(words: &[Word<'_>]) -> String {
    if let [word] = words {
        return word.value.clone();
    }
    words
        .iter()
        .map(|word| {
            if word.raw.is_empty() {
                word.value.as_str()
            } else {
                word.raw
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn decode_powershell(encoded: &str) -> Option<String> {
    let data = STANDARD.decode(encoded).ok()?;
    let (code, rest) = data.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let script: String = char::decode_utf16(code.iter().copied().map(u16::from_le_bytes))
        .collect::<Result<_, _>>()
        .ok()?;
    Some(script.trim_start_matches('\u{feff}').to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known_executable(path: &str, _: Shell) -> Option<Executable> {
        match path {
            "Fixture App.exe" => Some(Executable::Gui),
            "Fixture.exe" => Some(Executable::Console),
            _ => None,
        }
    }

    #[test]
    fn argv_only_parses_script_text_for_interpreters() {
        assert!(
            classify_argv(&["git.exe", "commit", "ok && explorer"], &known_executable).is_none()
        );
        assert!(classify_argv(&["Fixture App.exe", "--headless"], &known_executable).is_some());
        let script = r#"bash -c 'cmd /c "bash -c explorer"'"#;
        assert!(classify_argv(&["pwsh.exe", "-Command", script], &known_executable).is_some());
    }

    #[test]
    fn powershell_call_operator_invokes_quoted_executables() {
        assert!(
            classify(
                "Write-Output ('explorer')",
                Some(Shell::PowerShell),
                &known_executable
            )
            .is_none()
        );
        assert!(
            classify(
                r#"& 'Fixture App.exe'"#,
                Some(Shell::PowerShell),
                &known_executable
            )
            .is_some()
        );
        assert!(classify("& { explorer }", Some(Shell::PowerShell), &known_executable).is_some());
    }

    #[test]
    fn posix_data_and_code_are_distinct() {
        let classify = |script| classify(script, Some(Shell::Posix), &known_executable);
        assert!(classify("cat <<EOF; echo done | bash\nexplorer\nEOF").is_none());
        assert!(classify("cat <<'EOF' | bash\nexplorer\nEOF").is_some());
        assert!(classify("cat <<EOF\n$(explorer)\nEOF").is_some());
        assert!(classify("echo '$(( $(explorer) + 1 ))'").is_none());
        assert!(classify("echo \"$(( $(explorer) + 1 ))\"").is_some());
    }
}
