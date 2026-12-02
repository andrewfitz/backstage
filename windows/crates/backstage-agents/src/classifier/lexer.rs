use super::{MAX_DEPTH, Shell, program_name};

pub(super) struct Word<'a> {
    pub value: String,
    pub raw: &'a str,
    pub quoted: bool,
}

pub(super) enum Fragment<'a> {
    Code(&'a str, Shell),
    Launch {
        target: Option<String>,
        command_line: bool,
    },
}

#[derive(Default)]
pub(super) struct Parsed<'a> {
    pub commands: Vec<Vec<Word<'a>>>,
    pub fragments: Vec<Fragment<'a>>,
}

struct HereDoc {
    delimiter: String,
    strip_tabs: bool,
    literal: bool,
    reader: Option<Shell>,
}

struct Lexer<'a> {
    input: &'a str,
    shell: Shell,
    at: usize,
    expansion_depth: usize,
    fragments: Vec<Fragment<'a>>,
}

pub(super) fn parse(input: &str, shell: Shell) -> Parsed<'_> {
    let mut lexer = Lexer {
        input,
        shell,
        at: 0,
        expansion_depth: 0,
        fragments: Vec::new(),
    };
    let mut commands = Vec::new();
    let mut command = Vec::<Word<'_>>::new();
    let mut docs = Vec::<HereDoc>::new();
    let mut current_doc = None;
    let mut piped_doc = None;
    while let Some(byte) = lexer.peek() {
        match byte {
            b' ' | b'\t' => lexer.at += 1,
            b'\n' | b'\r' => {
                lexer.newline();
                current_doc = None;
                piped_doc = None;
                finish(&mut commands, &mut command);
                for doc in docs.drain(..) {
                    lexer.here_doc(doc);
                }
            }
            b'#' if shell != Shell::Cmd => lexer.skip_line(),
            b'<' if shell == Shell::PowerShell && lexer.rest().starts_with("<#") => {
                lexer.at += lexer
                    .rest()
                    .find("#>")
                    .map_or(lexer.rest().len(), |end| end + 2);
            }
            b'<' if lexer.rest().starts_with("<<") && shell != Shell::Posix => {
                return Parsed::default();
            }
            b'<' if lexer.rest().starts_with("<<") && !lexer.rest().starts_with("<<<") => {
                lexer.at += 2;
                let strip_tabs = lexer.peek() == Some(b'-');
                lexer.at += usize::from(strip_tabs);
                lexer.skip_spaces();
                if let Some(delimiter) = lexer.word() {
                    let reader = command.first().and_then(|word| shell_reader(&word.value));
                    current_doc = Some(docs.len());
                    docs.push(HereDoc {
                        delimiter: delimiter.value,
                        strip_tabs,
                        literal: delimiter.quoted || delimiter.raw.contains('\\'),
                        reader,
                    });
                }
            }
            b'<' | b'>' => {
                // A redirection operand is a filename, not a command. In `2>&1`, `&` is
                // part of the redirection rather than a statement separator.
                if let Some(fd) = command.last()
                    && fd.value.bytes().all(|c| c.is_ascii_digit())
                    && fd.raw.as_bytes().as_ptr_range().end == lexer.rest().as_ptr()
                {
                    command.pop();
                }
                lexer.at += 1;
                if lexer.peek() == Some(byte) {
                    lexer.at += 1;
                }
                if byte == b'<' && lexer.peek() == Some(b'<') {
                    lexer.at += 1;
                }
                if lexer.peek() == Some(b'&') {
                    lexer.at += 1;
                }
                lexer.skip_spaces();
                lexer.word();
            }
            b'&' if shell == Shell::PowerShell
                && command.is_empty()
                && !lexer.rest().starts_with("&&") =>
            {
                lexer.at += 1;
                command.push(Word {
                    value: "&".into(),
                    raw: "&",
                    quoted: false,
                });
            }
            b'&' | b'|' | b';' if byte != b';' || shell != Shell::Cmd => {
                let pipeline = byte == b'|' && !lexer.rest().starts_with("||");
                piped_doc = current_doc.take().filter(|_| pipeline);
                finish(&mut commands, &mut command);
                lexer.at += 1;
                if lexer.peek() == Some(byte) {
                    lexer.at += 1;
                }
            }
            b'(' if shell != Shell::Cmd || is_cmd_group(&command) => {
                lexer.group(&command, b'(', b')');
                // An expression is a value when used as an argument. Its nested code
                // was scanned independently, and the following argument is still data.
            }
            b'{' if shell != Shell::Cmd => {
                lexer.group(&command, b'{', b'}');
            }
            b')' | b'}' if shell != Shell::Cmd => lexer.at += 1,
            _ => {
                let before = lexer.at;
                if let Some(word) = lexer.word() {
                    if command.is_empty()
                        && let Some(index) = piped_doc.take()
                    {
                        docs[index].reader = shell_reader(&word.value);
                    }
                    if shell == Shell::PowerShell && word.raw == "--%" {
                        lexer.stop_parsing(&mut command);
                    } else {
                        command.push(word);
                    }
                }
                if lexer.at == before {
                    lexer.character();
                }
            }
        }
    }
    finish(&mut commands, &mut command);
    Parsed {
        commands,
        fragments: lexer.fragments,
    }
}

pub(super) fn words(input: &str, shell: Shell) -> Vec<Word<'_>> {
    let mut lexer = Lexer {
        input,
        shell,
        at: 0,
        expansion_depth: 0,
        fragments: Vec::new(),
    };
    let mut words = Vec::new();
    lexer.skip_spaces();
    while let Some(word) = lexer.word() {
        words.push(word);
        lexer.skip_spaces();
    }
    words
}

fn finish<'a>(commands: &mut Vec<Vec<Word<'a>>>, command: &mut Vec<Word<'a>>) {
    if !command.is_empty() {
        commands.push(std::mem::take(command));
    }
}

fn is_cmd_group(command: &[Word<'_>]) -> bool {
    command.first().is_none_or(|word| {
        matches!(
            word.value
                .trim_start_matches('@')
                .to_ascii_lowercase()
                .as_str(),
            "if" | "else" | "for"
        )
    })
}

fn cmd_for_input(command: &[Word<'_>]) -> bool {
    command.first().is_some_and(|word| {
        word.value
            .trim_start_matches('@')
            .eq_ignore_ascii_case("for")
    }) && !command
        .iter()
        .any(|word| !word.quoted && word.value.eq_ignore_ascii_case("do"))
}

fn shell_reader(program: &str) -> Option<Shell> {
    match program_name(program).as_str() {
        "bash" | "sh" | "zsh" | "dash" | "ksh" => Some(Shell::Posix),
        _ => None,
    }
}

impl<'a> Lexer<'a> {
    fn peek(&self) -> Option<u8> {
        self.input.as_bytes().get(self.at).copied()
    }

    fn rest(&self) -> &'a str {
        &self.input[self.at..]
    }

    fn character(&mut self) -> Option<char> {
        let ch = self.rest().chars().next()?;
        self.at += ch.len_utf8();
        Some(ch)
    }

    fn skip_spaces(&mut self) {
        self.at += self
            .rest()
            .bytes()
            .take_while(|byte| matches!(byte, b' ' | b'\t'))
            .count();
    }

    fn skip_line(&mut self) {
        self.at += self.rest().find(['\r', '\n']).unwrap_or(self.rest().len());
    }

    fn newline(&mut self) {
        self.at += if self.rest().starts_with("\r\n") {
            2
        } else {
            1
        };
    }

    fn word(&mut self) -> Option<Word<'a>> {
        let start = self.at;
        let mut value = String::new();
        let mut quoted = false;
        let mut quote = None;
        while let Some(byte) = self.peek() {
            if let Some(open) = quote {
                if byte == open {
                    let doubled = self.shell == Shell::PowerShell
                        && self.rest().as_bytes().get(1) == Some(&open);
                    self.at += 1;
                    if doubled {
                        self.at += 1;
                        value.push(char::from(open));
                    } else {
                        quote = None;
                    }
                    continue;
                }
                if open == b'"' && self.escape(&mut value, true) {
                    continue;
                }
                if open == b'"'
                    && let Some(raw) = self.substitution()
                {
                    value.push_str(raw);
                    continue;
                }
            } else {
                if self.word_boundary(byte) {
                    break;
                }
                if self.shell == Shell::PowerShell
                    && let Some(here) = self.here_string()
                {
                    quoted = true;
                    value.push_str(here);
                    continue;
                }
                if byte == b'"' || (byte == b'\'' && self.shell != Shell::Cmd) {
                    self.at += 1;
                    quoted = true;
                    quote = Some(byte);
                    continue;
                }
                if self.escape(&mut value, false) {
                    continue;
                }
                if let Some(raw) = self.substitution() {
                    value.push_str(raw);
                    continue;
                }
            }
            value.extend(self.character());
        }
        (self.at > start).then(|| Word {
            value,
            raw: &self.input[start..self.at],
            quoted,
        })
    }

    fn word_boundary(&self, byte: u8) -> bool {
        matches!(
            byte,
            b' ' | b'\t' | b'\n' | b'\r' | b'&' | b'|' | b'<' | b'>'
        ) || (self.shell != Shell::Cmd && matches!(byte, b';' | b'(' | b')' | b'{' | b'}'))
    }

    fn escape(&mut self, value: &mut String, double_quoted: bool) -> bool {
        let Some(next) = self.rest().as_bytes().get(1).copied() else {
            return false;
        };
        let escapes = match self.shell {
            Shell::Cmd => self.peek() == Some(b'^') && !double_quoted,
            Shell::PowerShell => self.peek() == Some(b'`'),
            Shell::Posix => {
                self.peek() == Some(b'\\')
                    && (!double_quoted
                        || matches!(next, b'\\' | b'"' | b'$' | b'`' | b'\r' | b'\n'))
            }
        };
        if !escapes {
            return false;
        }
        self.at += 1;
        if matches!(next, b'\r' | b'\n') {
            self.newline();
        } else {
            value.extend(self.character());
        }
        true
    }

    fn substitution(&mut self) -> Option<&'a str> {
        let start = self.at;
        if self.shell == Shell::Cmd {
            return None;
        }
        if self.rest().starts_with("$(") {
            let Some(end) = balanced(self.input, self.at + 1, self.shell, b'(', b')') else {
                self.at = self.input.len();
                return Some(&self.input[start..]);
            };
            let body = &self.input[self.at + 2..end];
            if self.shell == Shell::Posix && body.starts_with('(') && body.ends_with(')') {
                self.expansions(&body[1..body.len() - 1]);
            } else {
                self.fragments.push(Fragment::Code(body, self.shell));
            }
            self.at = end + 1;
        } else if self.shell == Shell::Posix && self.peek() == Some(b'`') {
            let end = closing_quote(self.input, self.at, b'`', b'\\', false)?;
            self.fragments
                .push(Fragment::Code(&self.input[self.at + 1..end], self.shell));
            self.at = end + 1;
        } else {
            return None;
        }
        Some(&self.input[start..self.at])
    }

    fn expansions(&mut self, input: &'a str) {
        if self.expansion_depth >= MAX_DEPTH {
            return;
        }
        let mut found = Lexer {
            input,
            shell: self.shell,
            at: 0,
            expansion_depth: self.expansion_depth + 1,
            fragments: Vec::new(),
        };
        let mut ignored = String::new();
        while found.peek().is_some() {
            if !found.escape(&mut ignored, true) && found.substitution().is_none() {
                found.character();
            }
            ignored.clear();
        }
        self.fragments.extend(found.fragments);
    }

    fn group(&mut self, command: &[Word<'a>], open: u8, close: u8) {
        let start = self.at;
        let Some(end) = balanced(self.input, start, self.shell, open, close) else {
            self.at = self.input.len();
            return;
        };
        let body = &self.input[start + 1..end];
        self.at = end + 1;
        match (self.shell, open) {
            (Shell::PowerShell, b'(') => {
                let previous = command.last();
                if previous.is_some_and(|word| !word.quoted && static_process_start(&word.value)) {
                    self.launch(body, false);
                } else if self.com_launch(body) {
                    // The parenthesized `New-Object` is part of the launch expression.
                } else if previous.is_none_or(|word| {
                    word.raw.ends_with('=')
                        || word.raw.as_bytes().as_ptr_range().end != self.input[start..].as_ptr()
                }) {
                    self.fragments.push(Fragment::Code(body, self.shell));
                } else {
                    self.expansions(body);
                }
            }
            (Shell::PowerShell, b'{') if !script_block_runs(command) => {}
            (Shell::Posix, b'(') if body.starts_with('(') && body.ends_with(')') => {
                self.expansions(&body[1..body.len() - 1]);
            }
            (Shell::Cmd, b'(') if cmd_for_input(command) => {}
            _ => self.fragments.push(Fragment::Code(body, self.shell)),
        }
    }

    fn com_launch(&mut self, body: &'a str) -> bool {
        let object = words(body, Shell::PowerShell);
        let [new_object, option, class, ..] = object.as_slice() else {
            return false;
        };
        if !new_object.value.eq_ignore_ascii_case("New-Object")
            || !option.value.eq_ignore_ascii_case("-ComObject")
        {
            return false;
        }
        let tail = self.rest().trim_start();
        let Some((method, _)) = tail.strip_prefix('.').and_then(|tail| tail.split_once('(')) else {
            return false;
        };
        let method = method.trim().to_ascii_lowercase();
        let launches = match class.value.to_ascii_lowercase().as_str() {
            "shell.application" => matches!(method.as_str(), "shellexecute" | "open" | "explore"),
            "wscript.shell" => matches!(method.as_str(), "run" | "exec"),
            _ => false,
        };
        if !launches {
            return false;
        }
        let start = self.at + self.rest().find('(').unwrap_or_default();
        let Some(end) = balanced(self.input, start, self.shell, b'(', b')') else {
            return false;
        };
        self.launch(
            &self.input[start + 1..end],
            class.value.eq_ignore_ascii_case("WScript.Shell"),
        );
        self.at = end + 1;
        true
    }

    fn launch(&mut self, body: &'a str, command_line: bool) {
        self.fragments.push(Fragment::Launch {
            target: first_string(body),
            command_line,
        });
    }

    fn here_string(&mut self) -> Option<&'a str> {
        let bytes = self.rest().as_bytes();
        let (quote, opening) = match bytes {
            [b'@', quote @ (b'\'' | b'"'), b'\r', b'\n', ..] => (*quote, 4),
            [b'@', quote @ (b'\'' | b'"'), b'\n', ..] => (*quote, 3),
            _ => return None,
        };
        self.at += opening;
        let start = self.at;
        while self.peek().is_some() {
            if self.rest().as_bytes().starts_with(&[quote, b'@']) {
                let body = &self.input[start..self.at];
                self.at += 2;
                if quote == b'"' {
                    self.expansions(body);
                }
                return Some(body);
            }
            self.skip_line();
            if self.peek().is_some() {
                self.newline();
            }
        }
        Some(&self.input[start..])
    }

    fn here_doc(&mut self, doc: HereDoc) {
        let start = self.at;
        let end = loop {
            let line_start = self.at;
            self.skip_line();
            let mut line = &self.input[line_start..self.at];
            if doc.strip_tabs {
                line = line.trim_start_matches('\t');
            }
            if self.peek().is_some() {
                self.newline();
            } else if line != doc.delimiter {
                break self.input.len();
            }
            if line == doc.delimiter {
                break line_start;
            }
        };
        let body = &self.input[start..end];
        if let Some(shell) = doc.reader {
            self.fragments.push(Fragment::Code(body, shell));
        } else if !doc.literal {
            self.expansions(body);
        }
    }

    fn stop_parsing(&mut self, command: &mut Vec<Word<'a>>) {
        let start = self.at;
        self.at += self
            .rest()
            .find(['|', '\r', '\n'])
            .unwrap_or(self.rest().len());
        command.extend(words(&self.input[start..self.at], Shell::Cmd));
    }
}

fn script_block_runs(command: &[Word<'_>]) -> bool {
    command.first().is_none_or(|word| {
        matches!(
            word.value.to_ascii_lowercase().as_str(),
            "&" | "if"
                | "elseif"
                | "else"
                | "switch"
                | "foreach"
                | "for"
                | "while"
                | "do"
                | "try"
                | "catch"
                | "finally"
                | "invoke-command"
                | "foreach-object"
                | "where-object"
                | "start-job"
                | "%"
                | "?"
        )
    })
}

fn static_process_start(word: &str) -> bool {
    word.eq_ignore_ascii_case("[Diagnostics.Process]::Start")
        || word.eq_ignore_ascii_case("[System.Diagnostics.Process]::Start")
}

fn first_string(body: &str) -> Option<String> {
    let body = body.trim_start();
    let quote = *body.as_bytes().first()?;
    if !matches!(quote, b'\'' | b'"') {
        return None;
    }
    let end = closing_quote(body, 0, quote, if quote == b'"' { b'`' } else { 0 }, true)?;
    let tail = body[end + 1..].trim_start();
    if !tail.is_empty() && !tail.starts_with(',') {
        return None;
    }
    let mut words = words(&body[..end + 1], Shell::PowerShell).into_iter();
    words.next().map(|word| word.value)
}

fn closing_quote(input: &str, open: usize, quote: u8, escape: u8, doubled: bool) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut at = open + 1;
    while let Some(&byte) = bytes.get(at) {
        if byte == escape || (doubled && byte == quote && bytes.get(at + 1) == Some(&quote)) {
            at += 2;
        } else if byte == quote {
            return Some(at);
        } else {
            at += 1;
        }
    }
    None
}

fn balanced(input: &str, start: usize, shell: Shell, open: u8, close: u8) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut level = 1;
    let mut at = start + 1;
    let escape = match shell {
        Shell::Cmd => b'^',
        Shell::PowerShell => b'`',
        Shell::Posix => b'\\',
    };
    while let Some(&byte) = bytes.get(at) {
        if byte == escape {
            at += 2;
            continue;
        }
        if byte == b'"' || (byte == b'\'' && shell != Shell::Cmd) {
            let quote_escape = if byte == b'"' && shell != Shell::Cmd {
                escape
            } else {
                0
            };
            at = closing_quote(input, at, byte, quote_escape, shell == Shell::PowerShell)?;
        } else if byte == open {
            level += 1;
        } else if byte == close {
            level -= 1;
            if level == 0 {
                return Some(at);
            }
        }
        at += 1;
    }
    None
}
