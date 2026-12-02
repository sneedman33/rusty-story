//! Terminal footer console and ANSI log routing.
//!
//! When the server is attached to a real terminal, the last two rows are a
//! fixed footer: a live status line and the `vs>` input line. Logs and command
//! replies scroll in the region above it. The periodic metrics report then
//! updates the footer instead of printing timestamped lines that move the
//! prompt.
//!
//! Non-TTY runs keep the traditional line-oriented output.

use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use tokio::sync::mpsc::UnboundedSender;
use tracing_subscriber::filter::FilterFn;
use tracing_subscriber::fmt::writer::MakeWriter;
use tracing_subscriber::prelude::*;
use tracing_subscriber::EnvFilter;

use crate::metrics::METRICS_TARGET;

const PROMPT: &str = "vs> ";
const MIN_ROWS: u16 = 4;
const MIN_COLS: u16 = 20;

static UI: OnceLock<Arc<TerminalUi>> = OnceLock::new();
static LOG_FILE: OnceLock<Arc<Mutex<File>>> = OnceLock::new();
static ORIGINAL_TERMIOS: Mutex<Option<libc::termios>> = Mutex::new(None);
static RESIZED: AtomicBool = AtomicBool::new(false);
static RESTORED: AtomicBool = AtomicBool::new(false);

/// A line submitted by the terminal input thread.
pub(crate) enum InputEvent {
    Line(String),
    Eof,
}

/// Install the footer console (when possible), the optional log file and the
/// tracing subscriber. Must run before the first tracing event.
pub(crate) fn init(log_file: Option<&Path>, no_tui: bool) {
    if let Some(path) = log_file {
        match open_log_file(path) {
            Ok(file) => {
                let _ = LOG_FILE.set(Arc::new(Mutex::new(file)));
            }
            Err(err) => eprintln!("could not open log file {}: {err}", path.display()),
        }
    }

    let interactive = !no_tui
        && io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && terminal_size().is_some_and(|(rows, cols)| rows >= MIN_ROWS && cols >= MIN_COLS);
    if interactive {
        match TerminalUi::start() {
            Ok(ui) => {
                let _ = UI.set(Arc::new(ui));
            }
            Err(err) => eprintln!("interactive console disabled: {err}"),
        }
    }

    init_tracing();
}

fn open_log_file(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    OpenOptions::new().create(true).append(true).open(path)
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("vs_server=info,info"));
    let ui_active = UI.get().is_some();
    let ansi = ui_active || io::stdout().is_terminal();
    let metrics_filter = FilterFn::new(move |meta: &tracing::Metadata<'_>| {
        !(ui_active && meta.target() == METRICS_TARGET)
    });

    let terminal_layer = tracing_subscriber::fmt::layer()
        .with_writer(LogMakeWriter)
        .with_ansi(ansi)
        .with_filter(metrics_filter);

    let file_layer = LOG_FILE.get().cloned().map(|file| {
        tracing_subscriber::fmt::layer()
            .with_writer(FileMakeWriter { file })
            .with_ansi(false)
    });

    tracing_subscriber::registry()
        .with(filter)
        .with(terminal_layer)
        .with(file_layer)
        .with(crate::monitor::ErrorCountLayer)
        .init();
}

/// True when the interactive footer is active.
pub(crate) fn is_active() -> bool {
    UI.get().is_some()
}

/// Update the fixed status line. No-op without an interactive terminal.
pub(crate) fn set_status(status: &str) {
    if let Some(ui) = UI.get() {
        ui.set_status(status);
    }
}

/// Print one reply or log line above the footer.
pub(crate) fn log_line(line: &str) {
    if let Some(ui) = UI.get() {
        ui.log_line(line);
    } else {
        println!("{line}");
    }
}

/// Start the raw terminal input thread. The async console task receives
/// complete command lines from the returned channel.
pub(crate) fn spawn_input(
    tx: UnboundedSender<InputEvent>,
) -> Option<std::thread::JoinHandle<()>> {
    let ui = UI.get().cloned()?;
    Some(std::thread::spawn(move || input_loop(ui, tx)))
}

/// Restore the terminal. Safe to call repeatedly and from exit/panic paths.
pub(crate) fn restore() {
    if UI.get().is_none() {
        RESTORED.store(true, Ordering::SeqCst);
        return;
    }
    if RESTORED.swap(true, Ordering::SeqCst) {
        return;
    }
    let rows = terminal_size().map(|(rows, _)| rows).unwrap_or(24);
    {
        let mut out = io::stdout().lock();
        let _ = write!(out, "\x1b[r\x1b[?25h\x1b[{rows};1H\n");
        let _ = out.flush();
    }
    if let Some(original) = ORIGINAL_TERMIOS
        .lock()
        .ok()
        .and_then(|mut guard| guard.take())
    {
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &original);
        }
    }
}

struct TerminalUi {
    state: Mutex<UiState>,
}

struct UiState {
    rows: u16,
    cols: u16,
    status: String,
    input: String,
    cursor: usize,
}

impl TerminalUi {
    fn start() -> io::Result<Self> {
        let (rows, cols) = terminal_size()
            .ok_or_else(|| io::Error::new(io::ErrorKind::Other, "terminal size unavailable"))?;
        let mut original: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut original) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut raw = original;
        raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::IEXTEN);
        raw.c_lflag |= libc::ISIG;
        raw.c_iflag &= !libc::IXON;
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }
        *ORIGINAL_TERMIOS.lock().expect("termios lock") = Some(original);
        unsafe {
            libc::signal(
                libc::SIGWINCH,
                handle_winch as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
            libc::atexit(restore_at_exit);
        }
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore();
            default_hook(info);
        }));

        let ui = Self {
            state: Mutex::new(UiState {
                rows,
                cols,
                status: String::new(),
                input: String::new(),
                cursor: 0,
            }),
        };
        {
            let mut state = ui.state.lock().expect("console ui lock");
            ui.apply_scroll_region(&mut state);
        }
        ui.draw_footer();
        Ok(ui)
    }

    fn apply_scroll_region(&self, state: &mut UiState) {
        let mut out = io::stdout().lock();
        let bottom = state.rows.saturating_sub(2).max(1);
        let _ = write!(
            out,
            "\x1b[1;{bottom}r\x1b[{bottom};1H\x1b[?25h"
        );
        let _ = out.flush();
    }

    fn draw_footer(&self) {
        let mut state = self.state.lock().expect("console ui lock");
        if RESIZED.swap(false, Ordering::Relaxed) {
            if let Some((rows, cols)) = terminal_size() {
                if rows >= MIN_ROWS && cols >= MIN_COLS {
                    state.rows = rows;
                    state.cols = cols;
                    self.apply_scroll_region(&mut state);
                }
            }
        }
        let mut out = io::stdout().lock();
        let status = fit_line(&state.status, state.cols.saturating_sub(1) as usize);
        let _ = write!(
            out,
            "\x1b[{};1H\x1b[2K{}",
            state.rows.saturating_sub(1),
            status
        );
        let chars: Vec<char> = state.input.chars().collect();
        let cursor = state.cursor.min(chars.len());
        let available = (state.cols as usize).saturating_sub(PROMPT.len()).max(1);
        let start = cursor.saturating_sub(available.saturating_sub(1));
        let end = (start + available).min(chars.len());
        let visible: String = chars[start..end].iter().collect();
        let _ = write!(
            out,
            "\x1b[{};1H\x1b[2K{}{}",
            state.rows, PROMPT, visible
        );
        let col = PROMPT.len() + cursor.saturating_sub(start);
        let _ = write!(out, "\x1b[{};{}H", state.rows, col + 1);
        let _ = out.flush();
    }

    fn set_status(&self, status: &str) {
        self.state.lock().expect("console ui lock").status = status.to_string();
        self.draw_footer();
    }

    fn set_input(&self, input: &str, cursor: usize) {
        {
            let mut state = self.state.lock().expect("console ui lock");
            state.input = input.to_string();
            state.cursor = cursor;
        }
        self.draw_footer();
    }

    fn log_line(&self, text: &str) {
        {
            let state = self.state.lock().expect("console ui lock");
            let bottom = state.rows.saturating_sub(2).max(1);
            let mut out = io::stdout().lock();
            for line in text.split('\n') {
                let line = line.trim_end_matches('\r');
                let _ = write!(out, "\x1b[{bottom};1H\x1b[2K{line}\n");
            }
            let _ = out.flush();
        }
        self.draw_footer();
    }
}

extern "C" fn handle_winch(_signal: libc::c_int) {
    RESIZED.store(true, Ordering::Relaxed);
}

extern "C" fn restore_at_exit() {
    restore();
}

fn terminal_size() -> Option<(u16, u16)> {
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    let result = unsafe {
        libc::ioctl(
            libc::STDOUT_FILENO,
            libc::TIOCGWINSZ as libc::c_ulong,
            &mut size,
        )
    };
    if result != 0 || size.ws_row == 0 || size.ws_col == 0 {
        None
    } else {
        Some((size.ws_row, size.ws_col))
    }
}

fn fit_line(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let mut out = String::with_capacity(width);
    for ch in text.chars() {
        if out.chars().count() >= width {
            break;
        }
        out.push(ch);
    }
    out
}

/// Tracing writer that feeds the footer log area (or stdout without a TTY).
struct LogMakeWriter;

struct LogWriter {
    ui: Option<Arc<TerminalUi>>,
    buffer: Vec<u8>,
}

impl<'a> MakeWriter<'a> for LogMakeWriter {
    type Writer = LogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        LogWriter {
            ui: UI.get().cloned(),
            buffer: Vec::new(),
        }
    }
}

impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(ui) = &self.ui {
            self.buffer.extend_from_slice(buf);
            while let Some(index) = self.buffer.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=index).collect();
                let text = String::from_utf8_lossy(&line[..line.len().saturating_sub(1)]);
                ui.log_line(text.trim_end_matches('\r'));
            }
            return Ok(buf.len());
        }
        io::stdout().write_all(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(ui) = &self.ui {
            if !self.buffer.is_empty() {
                let text = String::from_utf8_lossy(&self.buffer);
                ui.log_line(text.trim_end_matches(['\r', '\n']));
                self.buffer.clear();
            }
            return Ok(());
        }
        io::stdout().flush()
    }
}

struct FileMakeWriter {
    file: Arc<Mutex<File>>,
}

struct FileLogWriter {
    file: Arc<Mutex<File>>,
}

impl<'a> MakeWriter<'a> for FileMakeWriter {
    type Writer = FileLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        FileLogWriter {
            file: Arc::clone(&self.file),
        }
    }
}

impl Write for FileLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file
            .lock()
            .expect("log file lock")
            .write_all(buf)
            .map(|_| buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.lock().expect("log file lock").flush()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Char(char),
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    ClearLine,
    Redraw,
    Ignore,
    Eof,
}

struct StdinReader {
    utf8: Vec<u8>,
}

impl StdinReader {
    fn new() -> Self {
        Self { utf8: Vec::new() }
    }

    fn read_byte(&mut self) -> io::Result<Option<u8>> {
        let mut byte = [0u8; 1];
        loop {
            match io::stdin().read(&mut byte) {
                Ok(0) => return Ok(None),
                Ok(_) => return Ok(Some(byte[0])),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
    }

    fn read_key(&mut self) -> io::Result<Option<Key>> {
        let Some(byte) = self.read_byte()? else {
            return Ok(None);
        };
        if byte == 0x1b {
            return self.read_escape();
        }
        let key = match byte {
            b'\r' | b'\n' => Key::Enter,
            0x7f | 0x08 => Key::Backspace,
            0x01 => Key::Home,
            0x05 => Key::End,
            0x15 => Key::ClearLine,
            0x0c => Key::Redraw,
            0x04 => Key::Eof,
            0x03 => {
                // ISIG normally turns this into SIGINT, but keep a fallback.
                unsafe { libc::raise(libc::SIGINT) };
                Key::Ignore
            }
            b'\t' => Key::Ignore,
            0..=0x1f => Key::Ignore,
            _ => return self.read_utf8(byte).map(Some),
        };
        Ok(Some(key))
    }

    fn read_utf8(&mut self, first: u8) -> io::Result<Key> {
        self.utf8.clear();
        self.utf8.push(first);
        loop {
            match std::str::from_utf8(&self.utf8) {
                Ok(text) => {
                    let ch = text.chars().next().unwrap_or('\u{fffd}');
                    self.utf8.clear();
                    return Ok(Key::Char(ch));
                }
                Err(err) if err.error_len().is_none() => {
                    let Some(byte) = self.read_byte()? else {
                        self.utf8.clear();
                        return Ok(Key::Ignore);
                    };
                    self.utf8.push(byte);
                }
                Err(_) => {
                    self.utf8.clear();
                    return Ok(Key::Char('\u{fffd}'));
                }
            }
        }
    }

    fn read_escape(&mut self) -> io::Result<Option<Key>> {
        let Some(second) = self.read_byte()? else {
            return Ok(Some(Key::Ignore));
        };
        if second != b'[' && second != b'O' {
            return Ok(Some(Key::Ignore));
        }
        let mut sequence = Vec::new();
        for _ in 0..8 {
            let Some(byte) = self.read_byte()? else {
                break;
            };
            sequence.push(byte);
            if byte.is_ascii_alphabetic() || byte == b'~' {
                break;
            }
        }
        let key = match sequence.as_slice() {
            b"A" => Key::Up,
            b"B" => Key::Down,
            b"C" => Key::Right,
            b"D" => Key::Left,
            b"H" | b"1~" | b"7~" => Key::Home,
            b"F" | b"4~" | b"8~" => Key::End,
            b"3~" => Key::Delete,
            _ => Key::Ignore,
        };
        Ok(Some(key))
    }
}

struct LineEditor {
    chars: Vec<char>,
    cursor: usize,
    history: Vec<String>,
    history_pos: Option<usize>,
    stash: String,
}

impl Default for LineEditor {
    fn default() -> Self {
        Self {
            chars: Vec::new(),
            cursor: 0,
            history: Vec::new(),
            history_pos: None,
            stash: String::new(),
        }
    }
}

impl LineEditor {
    fn text(&self) -> String {
        self.chars.iter().collect()
    }

    fn cursor(&self) -> usize {
        self.cursor
    }

    fn set_text(&mut self, text: &str) {
        self.chars = text.chars().collect();
        self.cursor = self.chars.len();
    }

    fn insert(&mut self, ch: char) {
        self.chars.insert(self.cursor, ch);
        self.cursor += 1;
        self.history_pos = None;
    }

    fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.chars.remove(self.cursor);
        }
        self.history_pos = None;
    }

    fn delete(&mut self) {
        if self.cursor < self.chars.len() {
            self.chars.remove(self.cursor);
        }
        self.history_pos = None;
    }

    fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.chars.len());
    }

    fn home(&mut self) {
        self.cursor = 0;
    }

    fn end(&mut self) {
        self.cursor = self.chars.len();
    }

    fn clear(&mut self) {
        self.chars.clear();
        self.cursor = 0;
        self.history_pos = None;
    }

    fn previous_history(&mut self) {
        if self.history.is_empty() {
            return;
        }
        match self.history_pos {
            None => {
                self.stash = self.text();
                self.history_pos = Some(self.history.len() - 1);
                let text = self.history[self.history.len() - 1].clone();
                self.set_text(&text);
            }
            Some(0) => {}
            Some(index) => {
                self.history_pos = Some(index - 1);
                let text = self.history[index - 1].clone();
                self.set_text(&text);
            }
        }
    }

    fn next_history(&mut self) {
        let Some(index) = self.history_pos else {
            return;
        };
        if index + 1 < self.history.len() {
            self.history_pos = Some(index + 1);
            let text = self.history[index + 1].clone();
            self.set_text(&text);
        } else {
            self.history_pos = None;
            let text = self.stash.clone();
            self.set_text(&text);
        }
    }

    fn take_line(&mut self) -> Option<String> {
        let line = self.text();
        self.chars.clear();
        self.cursor = 0;
        self.history_pos = None;
        if line.trim().is_empty() {
            return None;
        }
        if self.history.last().is_none_or(|last| last != &line) {
            self.history.push(line.clone());
            if self.history.len() > 200 {
                self.history.remove(0);
            }
        }
        Some(line)
    }
}

fn input_loop(ui: Arc<TerminalUi>, tx: UnboundedSender<InputEvent>) {
    let mut reader = StdinReader::new();
    let mut editor = LineEditor::default();
    loop {
        let key = match reader.read_key() {
            Ok(Some(key)) => key,
            Ok(None) => {
                let _ = tx.send(InputEvent::Eof);
                break;
            }
            Err(_) => {
                let _ = tx.send(InputEvent::Eof);
                break;
            }
        };
        match key {
            Key::Enter => {
                if let Some(line) = editor.take_line() {
                    ui.set_input("", 0);
                    if tx.send(InputEvent::Line(line)).is_err() {
                        break;
                    }
                } else {
                    ui.set_input("", 0);
                }
            }
            Key::Char(ch) => {
                editor.insert(ch);
                ui.set_input(&editor.text(), editor.cursor());
            }
            Key::Backspace => {
                editor.backspace();
                ui.set_input(&editor.text(), editor.cursor());
            }
            Key::Delete => {
                editor.delete();
                ui.set_input(&editor.text(), editor.cursor());
            }
            Key::Left => {
                editor.left();
                ui.set_input(&editor.text(), editor.cursor());
            }
            Key::Right => {
                editor.right();
                ui.set_input(&editor.text(), editor.cursor());
            }
            Key::Home => {
                editor.home();
                ui.set_input(&editor.text(), editor.cursor());
            }
            Key::End => {
                editor.end();
                ui.set_input(&editor.text(), editor.cursor());
            }
            Key::Up => {
                editor.previous_history();
                ui.set_input(&editor.text(), editor.cursor());
            }
            Key::Down => {
                editor.next_history();
                ui.set_input(&editor.text(), editor.cursor());
            }
            Key::ClearLine => {
                editor.clear();
                ui.set_input("", 0);
            }
            Key::Redraw => ui.draw_footer(),
            Key::Eof => {
                if editor.chars.is_empty() {
                    let _ = tx.send(InputEvent::Eof);
                    break;
                }
                editor.delete();
                ui.set_input(&editor.text(), editor.cursor());
            }
            Key::Ignore => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_editor_edits_and_navigates() {
        let mut editor = LineEditor::default();
        for ch in "give".chars() {
            editor.insert(ch);
        }
        assert_eq!(editor.text(), "give");
        editor.left();
        editor.insert('X');
        assert_eq!(editor.text(), "givXe");
        editor.backspace();
        assert_eq!(editor.text(), "give");
        editor.home();
        editor.delete();
        assert_eq!(editor.text(), "ive");
        editor.end();
        assert_eq!(editor.cursor(), 3);
        editor.clear();
        assert_eq!(editor.text(), "");
    }

    #[test]
    fn line_editor_history_round_trips() {
        let mut editor = LineEditor::default();
        editor.set_text("first");
        assert_eq!(editor.take_line().as_deref(), Some("first"));
        editor.set_text("second");
        assert_eq!(editor.take_line().as_deref(), Some("second"));
        editor.previous_history();
        assert_eq!(editor.text(), "second");
        editor.previous_history();
        assert_eq!(editor.text(), "first");
        editor.next_history();
        assert_eq!(editor.text(), "second");
        editor.next_history();
        assert_eq!(editor.text(), "");
    }

    #[test]
    fn status_is_truncated_to_terminal_width() {
        assert_eq!(fit_line("abcdef", 3), "abc");
        assert_eq!(fit_line("abc", 10), "abc");
        assert_eq!(fit_line("abc", 0), "");
    }
}
