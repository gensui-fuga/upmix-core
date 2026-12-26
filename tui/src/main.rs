//! Terminal UI for upmix-core (ratatui + crossterm).
//!
//! Usage: `upmix-tui [input.flac]` (`upmix-tui --help` for the full usage).
//!
//! Keys: Tab / ↑↓ switch parameter, ←→ adjust, Enter start, e edit input path,
//! q / Esc / Ctrl+C quit (ignored while a job is running).

use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Gauge, Paragraph, Wrap};
use ratatui::{Frame, Terminal};

use upmix_core::{UpmixConfig, Upmixer};

const USAGE: &str = "\
upmix-tui — 5.1 上混终端界面（仅快速 STFT 模式，输入需为双声道立体声）

用法:
  upmix-tui [选项] [输入音频文件]

选项:
  -h, --help     显示本帮助并退出
  -V, --version  显示版本并退出
  --             之后的参数一律当作输入文件

界面按键:
  Tab / ↑↓          选择参数
  ← / →             调整参数
  Enter             开始处理（运行中忽略）
  e                 编辑输入路径（Enter 确认 / Esc 取消，支持 ~/）
  q / Esc / Ctrl+C  空闲时退出；运行中只显示提示、不退出

说明: 本界面仅使用快速 STFT 模式；自动分离模式请用 `upmix-core --mode auto`
或新桌面界面。运行中参数与输入锁定，等当前任务结束才能修改。
";

enum Cli {
    Run(Option<PathBuf>),
    Handled,
}

enum Msg {
    Progress(usize, usize),
    Done(Result<PathBuf, String>),
}

struct Param {
    name: &'static str,
    value: f64,
    min: f64,
    max: f64,
    step: f64,
    unit: &'static str,
}

struct App {
    input: Option<PathBuf>,
    edit: Option<String>,
    params: Vec<Param>,
    sel: usize,
    status: String,
    progress: f32,
    running: bool,
    failed: bool,
    rx: Option<Receiver<Msg>>,
    started: Option<Instant>,
    planned_out: Option<PathBuf>,
}

impl App {
    fn new(input: Option<PathBuf>) -> Self {
        let status = match &input {
            Some(p) => match describe_input(p) {
                Ok(s) => s,
                Err(e) => format!("{e}（按 e 修改路径，或清理旧的同名输出）"),
            },
            None => "尚无输入文件：按 e 输入路径，或退出后用 upmix-tui <文件> 启动".to_owned(),
        };
        Self {
            input,
            edit: None,
            params: vec![
                Param {
                    name: "LFE gain",
                    value: -3.0,
                    min: -18.0,
                    max: 6.0,
                    step: 1.0,
                    unit: "dB",
                },
                Param {
                    name: "Surround gain",
                    value: -3.0,
                    min: -12.0,
                    max: 0.0,
                    step: 0.5,
                    unit: "dB",
                },
                Param {
                    name: "Surround delay",
                    value: 12.0,
                    min: 0.0,
                    max: 30.0,
                    step: 1.0,
                    unit: "ms",
                },
                Param {
                    name: "Vocal focus",
                    value: 2.0,
                    min: 0.0,
                    max: 6.0,
                    step: 0.5,
                    unit: "dB",
                },
            ],
            sel: 0,
            status,
            progress: 0.0,
            running: false,
            failed: false,
            rx: None,
            started: None,
            planned_out: None,
        }
    }

    fn config(&self) -> UpmixConfig {
        let get = |i: usize| self.params[i].value;
        UpmixConfig {
            lfe_gain_db: get(0),
            surround_gain_db: get(1),
            surround_delay_ms: get(2),
            vocal_boost_db: get(3),
            ..Default::default()
        }
    }

    fn start(&mut self) {
        let Some(input) = self.input.clone() else {
            self.status =
                "尚无输入文件：按 e 输入路径，或退出后用 upmix-tui <文件> 启动".to_owned();
            return;
        };
        if let Err(e) = validate_input(&input) {
            self.status = format!("无法开始：{e}");
            self.progress = 0.0;
            self.failed = false;
            return;
        }
        let out_path = match next_output_path(&input) {
            Ok(p) => p,
            Err(e) => {
                self.status = format!("无法开始：{e}");
                self.progress = 0.0;
                self.failed = false;
                return;
            }
        };
        let cfg = self.config();
        let (tx, rx) = channel();
        self.rx = Some(rx);
        self.running = true;
        self.failed = false;
        self.progress = 0.0;
        self.started = Some(Instant::now());
        self.planned_out = Some(out_path.clone());
        self.status = format!("处理中…（快速 STFT）输出 → {}", out_path.display());
        std::thread::spawn(move || {
            let res = run_job(&input, &out_path, cfg, tx.clone());
            let _ = tx.send(Msg::Done(res));
        });
    }

    fn busy_status(&self) -> String {
        match &self.planned_out {
            Some(p) => format!(
                "处理中… 参数与输入已锁定，等它完成（运行中不退出）→ {}",
                p.display()
            ),
            None => "处理中… 参数与输入已锁定，等它完成（运行中不退出）".to_owned(),
        }
    }

    fn poll(&mut self) {
        let Some(rx) = &self.rx else { return };
        let mut done = None;
        let mut worker_died = false;
        loop {
            match rx.try_recv() {
                Ok(Msg::Progress(a, b)) => {
                    self.progress = if b > 0 { a as f32 / b as f32 } else { 0.0 }
                }
                Ok(Msg::Done(r)) => done = Some(r),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    worker_died = true;
                    break;
                }
            }
        }
        if worker_died && done.is_none() {
            // worker 线程 panic 时 tx 被 drop。旧代码的 `while let Ok(..)` 会把
            // 「暂时没消息」和「发送端已断开」一起吞掉：done 永远是 None、
            // running 永远是 true，进度条停在原地，Enter 再也点不了。
            // GUI 的 poll() 之前踩过同一个坑，这边当时漏了。
            self.running = false;
            self.rx = None;
            self.started = None;
            self.planned_out = None;
            self.failed = true;
            self.status =
                "后台线程异常退出（处理这个文件时 panic）。可按 Enter 重试，或按 e 换一个输入文件。"
                    .to_owned();
            return;
        }
        if let Some(r) = done {
            self.running = false;
            self.rx = None;
            let secs = self
                .started
                .take()
                .map(|s| s.elapsed().as_secs_f32())
                .unwrap_or(0.0);
            match r {
                Ok(p) => {
                    self.failed = false;
                    self.progress = 1.0;
                    self.planned_out = Some(p.clone());
                    self.status = format!("完成，用时 {secs:.1}s：已写入 {}", p.display());
                }
                Err(e) => {
                    // 失败不把进度条拉满：保留失败前的进度，并把 Gauge 变红。
                    self.failed = true;
                    self.progress = self.progress.clamp(0.0, 1.0);
                    self.planned_out = None;
                    self.status = format!("失败：{e}");
                }
            }
        }
    }
}

/// 启动/确认输入路径时的廉价校验：存在、是普通文件、可读。
/// 声道数（6 声道之类）要等解码时才能发现，放在 run_job 里报错。
fn validate_input(path: &Path) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("无法访问 {}：{e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("不是普通文件：{}", path.display()));
    }
    std::fs::File::open(path)
        .map(|_| ())
        .map_err(|e| format!("输入文件不可读：{}（{e}）", path.display()))
}

/// 计算下一个可用的输出路径：`<stem>_5.1.flac`、`<stem> (2)_5.1.flac`…
/// 用 OsString 拼名字，非 UTF-8 文件名（Linux 上 GBK 之类）不会退化成 track。
fn next_output_path(input: &Path) -> Result<PathBuf, String> {
    let dir = input
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = input
        .file_stem()
        .unwrap_or_else(|| std::ffi::OsStr::new("track"));
    let mut name = stem.to_os_string();
    name.push("_5.1.flac");
    let mut out_path = dir.join(Path::new(&name));
    let mut n = 2u32;
    while out_path.exists() {
        if n > 999 {
            return Err("同名输出已超过 999 个，请先清理旧的输出文件".to_owned());
        }
        let mut name = stem.to_os_string();
        name.push(" (");
        name.push(n.to_string());
        name.push(")_5.1.flac");
        out_path = dir.join(Path::new(&name));
        n += 1;
    }
    Ok(out_path)
}

/// 输入可用时返回「就绪」状态文本（含即将写入的目标路径），否则返回错误。
fn describe_input(path: &Path) -> Result<String, String> {
    validate_input(path)?;
    let out = next_output_path(path)?;
    Ok(format!(
        "就绪：{}（按 Enter 开始，输出 → {}）",
        path.display(),
        out.display()
    ))
}

fn expand_tilde(s: &str) -> PathBuf {
    let home = || {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
    };
    if s == "~" {
        if let Some(h) = home() {
            return h;
        }
    } else if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        if let Some(h) = home() {
            return h.join(rest);
        }
    }
    PathBuf::from(s)
}

fn run_job(
    input: &Path,
    out_path: &Path,
    cfg: UpmixConfig,
    tx: Sender<Msg>,
) -> Result<PathBuf, String> {
    let buf = upmix_core::fileio::read_any(input).map_err(|e| format!("读取输入失败：{e}"))?;
    if buf.num_channels() != 2 {
        return Err(format!(
            "输入为 {} 声道，需要双声道立体声",
            buf.num_channels()
        ));
    }
    let out = Upmixer::new(cfg)
        .process_with_progress(&buf, |a, b| {
            let _ = tx.send(Msg::Progress(a, b));
        })
        .map_err(|e| format!("上混失败：{e}"))?;
    // 开始处理时选的是当时不存在的名字；处理期间若被别的进程占用了，
    // 宁可报错也不静默覆盖对方的文件。
    if out_path.exists() {
        return Err(format!(
            "目标文件在处理期间被占用：{}，本次未写入",
            out_path.display()
        ));
    }
    upmix_core::fileio::write_any(out_path, &out, Some(input))
        .map_err(|e| format!("写入失败：{e}"))?;
    Ok(out_path.to_path_buf())
}

fn ui(frame: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(app.params.len() as u16 + 2),
            Constraint::Length(3),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(frame.area());

    // 标题只放文件名（完整路径在状态区/编辑框里），窄终端下不至于只剩半截路径。
    let input_text = app
        .input
        .as_ref()
        .map(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.display().to_string())
        })
        .unwrap_or_else(|| "<未选择>".into());
    let title = Paragraph::new(format!("Upmix → 5.1   输入：{input_text}"))
        .wrap(Wrap { trim: false })
        .block(Block::default().borders(Borders::ALL).title("upmix-tui"));
    frame.render_widget(title, chunks[0]);

    let mut lines = Vec::new();
    for (i, p) in app.params.iter().enumerate() {
        let marker = if i == app.sel { ">" } else { " " };
        let style = if i == app.sel {
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        lines.push(Line::from(Span::styled(
            format!(
                "{marker} {:<15} {:>7.1} {:<2}  [{:>5.1}, {:>5.1}]",
                p.name, p.value, p.unit, p.min, p.max
            ),
            style,
        )));
    }
    frame.render_widget(
        Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title("参数")),
        chunks[1],
    );

    let gauge_color = if app.failed { Color::Red } else { Color::Green };
    frame.render_widget(
        Gauge::default()
            .block(Block::default().borders(Borders::ALL).title("进度"))
            .gauge_style(Style::default().fg(gauge_color))
            .ratio(app.progress.clamp(0.0, 1.0) as f64),
        chunks[2],
    );

    frame.render_widget(
        Paragraph::new(app.status.clone())
            .wrap(Wrap { trim: false })
            .block(Block::default().borders(Borders::ALL).title("状态")),
        chunks[3],
    );

    let hint = match &app.edit {
        Some(buf) => format!("输入路径（Enter 确认 · Esc 取消 · 支持 ~）: {buf}▏"),
        None if app.running => "运行中：参数与输入已锁定，完成后可继续 · 仅快速 STFT".to_string(),
        None => "Tab/↑↓ 选择 · ←→ 调参 · Enter 开始 · e 路径 · q 退出 · 快速 STFT".to_string(),
    };
    frame.render_widget(Paragraph::new(hint), chunks[4]);
}

fn parse_args() -> anyhow::Result<Cli> {
    let mut input = None;
    let mut positional_only = false;
    for arg in std::env::args_os().skip(1) {
        if !positional_only {
            if let Some(s) = arg.to_str() {
                match s {
                    "--" => {
                        positional_only = true;
                        continue;
                    }
                    "-h" | "--help" => {
                        print!("{USAGE}");
                        return Ok(Cli::Handled);
                    }
                    "-V" | "--version" => {
                        println!("upmix-tui {}", env!("CARGO_PKG_VERSION"));
                        return Ok(Cli::Handled);
                    }
                    _ if s.starts_with('-') && s != "-" => {
                        anyhow::bail!("未知参数：{s}\n\n{USAGE}");
                    }
                    _ => {}
                }
            }
        }
        if input.is_some() {
            anyhow::bail!(
                "只接受一个输入文件，多余的参数：{}\n\n{USAGE}",
                Path::new(&arg).display()
            );
        }
        input = Some(PathBuf::from(arg));
    }
    Ok(Cli::Run(input))
}

fn install_panic_hook() {
    let original = std::panic::take_hook();
    let main_thread = std::thread::current().id();
    std::panic::set_hook(Box::new(move |info| {
        // 备用屏里打印的 panic 消息会随退出备用屏一起消失：主线程 panic 时
        // 先把终端还原到主屏再交给原本的 hook，这样退出码 101 之外用户还能看到错误。
        // worker 线程 panic 由 channel Disconnected 在界面里提示，不能把主线程的
        // 备用屏/raw mode 拆掉。
        if std::thread::current().id() == main_thread {
            let _ = disable_raw_mode();
            let mut out = io::stdout();
            let _ = execute!(out, LeaveAlternateScreen, crossterm::cursor::Show);
        }
        original(info);
    }));
}

fn main() -> anyhow::Result<()> {
    let input = match parse_args()? {
        Cli::Run(input) => input,
        Cli::Handled => return Ok(()),
    };
    if !io::stdout().is_terminal() || !io::stdin().is_terminal() {
        anyhow::bail!("upmix-tui 需要在交互式终端里运行（stdout/stdin 不能重定向到文件或管道）");
    }
    let mut app = App::new(input);

    // Drop 守卫：run() 出错/提前返回时也要把终端还原（关 raw 模式、退出备用屏、
    // 显示光标），不然用户的 shell 会被留在 raw + alternate screen 里。
    struct RestoreTerm;
    impl Drop for RestoreTerm {
        fn drop(&mut self) {
            let _ = disable_raw_mode();
            let mut out = io::stdout();
            let _ = execute!(out, LeaveAlternateScreen, crossterm::cursor::Show);
        }
    }
    // 先装钩子、再建守卫，最后才改终端状态：enable_raw_mode 成功而
    // EnterAlternateScreen 失败时，守卫也已经存在，不会漏掉 raw mode 的还原。
    install_panic_hook();
    let _restore = RestoreTerm;
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, crossterm::cursor::Hide)?;
    let mut term = Terminal::new(CrosstermBackend::new(stdout))?;

    run(&mut term, &mut app)
}

fn run(term: &mut Terminal<CrosstermBackend<io::Stdout>>, app: &mut App) -> anyhow::Result<()> {
    loop {
        app.poll();
        term.draw(|f| ui(f, app))?;

        if !event::poll(Duration::from_millis(120))? {
            continue;
        }
        let Event::Key(k) = event::read()? else {
            continue;
        };
        if k.kind != KeyEventKind::Press {
            continue;
        }
        // 输入路径编辑模式：先于全局快捷键处理。Esc 取消、Enter 确认。
        if app.edit.is_some() {
            let mut buf = app.edit.take().unwrap();
            if k.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(k.code, KeyCode::Char('c') | KeyCode::Char('C'))
            {
                let status = match &app.input {
                    Some(p) => format!("已取消编辑，当前输入：{}", p.display()),
                    None => "已取消编辑".to_owned(),
                };
                app.status = status;
                continue;
            }
            match k.code {
                KeyCode::Enter => {
                    let s = buf.trim().to_string();
                    if s.is_empty() {
                        app.status = "路径为空，未更改".to_owned();
                    } else {
                        let path = expand_tilde(&s);
                        match describe_input(&path) {
                            Ok(status) => {
                                app.input = Some(path);
                                app.status = status;
                            }
                            Err(e) => app.status = format!("路径未更改：{e}"),
                        }
                    }
                }
                KeyCode::Esc => app.status = "已取消编辑".to_owned(),
                KeyCode::Backspace => {
                    buf.pop();
                    app.edit = Some(buf);
                }
                KeyCode::Char(c) if !c.is_control() => {
                    buf.push(c);
                    app.edit = Some(buf);
                }
                _ => app.edit = Some(buf),
            }
            continue;
        }
        // 运行中退出键不生效：退出 = 切断写盘，只在空闲时允许。
        if k.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(k.code, KeyCode::Char('c') | KeyCode::Char('C'))
        {
            if app.running {
                let status = app.busy_status();
                app.status = status;
            } else {
                return Ok(());
            }
            continue;
        }
        if matches!(
            k.code,
            KeyCode::Char('q') | KeyCode::Char('Q') | KeyCode::Esc
        ) {
            if app.running {
                let status = app.busy_status();
                app.status = status;
            } else {
                return Ok(());
            }
            continue;
        }
        if app.running {
            // 运行中不改变任何选中/参数/输入：本轮任务用的是启动时的快照。
            if matches!(
                k.code,
                KeyCode::Tab
                    | KeyCode::BackTab
                    | KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Enter
                    | KeyCode::Char('e')
                    | KeyCode::Char('E')
            ) {
                let status = app.busy_status();
                app.status = status;
            }
            continue;
        }
        match k.code {
            KeyCode::Tab | KeyCode::Down => {
                app.sel = (app.sel + 1) % app.params.len();
            }
            KeyCode::Up => {
                app.sel = (app.sel + app.params.len() - 1) % app.params.len();
            }
            KeyCode::Left => {
                let p = &mut app.params[app.sel];
                p.value = (p.value - p.step).max(p.min);
            }
            KeyCode::Right => {
                let p = &mut app.params[app.sel];
                p.value = (p.value + p.step).min(p.max);
            }
            KeyCode::Enter => app.start(),
            KeyCode::Char('e') | KeyCode::Char('E') => {
                app.edit = Some(
                    app.input
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default(),
                );
            }
            _ => {}
        }
    }
}
