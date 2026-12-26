//! Terminal UI for upmix-core (ratatui + crossterm).
//!
//! Usage: `upmix-tui [input.flac]`
//!
//! Keys: Tab / ↑↓ switch parameter, ←→ adjust, Enter start, q quit.

use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::execute;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Gauge, Paragraph};
use ratatui::{Frame, Terminal};

use upmix_core::{UpmixConfig, Upmixer};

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
    rx: Option<Receiver<Msg>>,
    started: Option<Instant>,
}

impl App {
    fn new(input: Option<PathBuf>) -> Self {
        let status = match &input {
            Some(p) => format!("Ready: {}", p.display()),
            None => "Usage: upmix-tui <input.flac>  (or pass a path)".to_owned(),
        };
        Self {
            input,
            edit: None,
            params: vec![
                Param { name: "LFE gain", value: -3.0, min: -18.0, max: 6.0, step: 1.0, unit: "dB" },
                Param { name: "Surround gain", value: -3.0, min: -12.0, max: 0.0, step: 0.5, unit: "dB" },
                Param { name: "Surround delay", value: 12.0, min: 0.0, max: 30.0, step: 1.0, unit: "ms" },
                Param { name: "Vocal focus", value: 2.0, min: 0.0, max: 6.0, step: 0.5, unit: "dB" },
            ],
            sel: 0,
            status,
            progress: 0.0,
            running: false,
            rx: None,
            started: None,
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
            self.status = "No input file.".to_owned();
            return;
        };
        let cfg = self.config();
        let (tx, rx) = channel();
        self.rx = Some(rx);
        self.running = true;
        self.progress = 0.0;
        self.started = Some(Instant::now());
        self.status = "Processing…".to_owned();
        std::thread::spawn(move || {
            let res = run_job(&input, cfg, tx.clone());
            let _ = tx.send(Msg::Done(res));
        });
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
            self.status =
                "后台线程异常退出（处理这个文件时 panic）。按 Enter 重试，或换个文件。".to_owned();
            return;
        }
        if let Some(r) = done {
            self.running = false;
            self.rx = None;
            self.progress = 1.0;
            let secs = self.started.take().map(|s| s.elapsed().as_secs_f32()).unwrap_or(0.0);
            self.status = match r {
                Ok(p) => format!("Done in {secs:.1}s → {}", p.display()),
                Err(e) => format!("Failed: {e}"),
            };
        }
    }
}

fn run_job(input: &std::path::Path, cfg: UpmixConfig, tx: Sender<Msg>) -> Result<PathBuf, String> {
    let buf = upmix_core::fileio::read_any(input).map_err(|e| e.to_string())?;
    if buf.num_channels() != 2 {
        return Err(format!("input is {}ch, need stereo", buf.num_channels()));
    }
    let out = Upmixer::new(cfg)
        .process_with_progress(&buf, |a, b| {
            let _ = tx.send(Msg::Progress(a, b));
        })
        .map_err(|e| e.to_string())?;
    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("track");
    // 已存在同名输出就自动加 (2)(3)…，不静默覆盖上一次的结果。
    let dir = input
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let mut out_path = dir.join(format!("{stem}_5.1.flac"));
    let mut n = 2u32;
    while out_path.exists() {
        out_path = dir.join(format!("{stem} ({n})_5.1.flac"));
        n += 1;
        if n > 999 {
            return Err("同名输出太多（>999），请先清理".into());
        }
    }
    upmix_core::fileio::write_any(&out_path, &out, Some(input)).map_err(|e| e.to_string())?;
    Ok(out_path)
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

    let title = Paragraph::new(format!(
        "Upmix → 5.1   input: {}",
        app.input
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<none>".into())
    ))
    .block(Block::default().borders(Borders::ALL).title("upmix-tui"));
    frame.render_widget(title, chunks[0]);

    let mut lines = Vec::new();
    for (i, p) in app.params.iter().enumerate() {
        let marker = if i == app.sel { ">" } else { " " };
        let style = if i == app.sel {
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        lines.push(Line::from(Span::styled(
            format!("{marker} {:<16} {:>7.1} {}", p.name, p.value, p.unit),
            style,
        )));
    }
    frame.render_widget(
        Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title("Parameters")),
        chunks[1],
    );

    frame.render_widget(
        Gauge::default()
            .block(Block::default().borders(Borders::ALL).title("Progress"))
            .gauge_style(Style::default().fg(Color::Green))
            .ratio(app.progress.clamp(0.0, 1.0) as f64),
        chunks[2],
    );

    frame.render_widget(
        Paragraph::new(app.status.clone()).block(Block::default().borders(Borders::ALL).title("Status")),
        chunks[3],
    );

    let hint = match &app.edit {
        Some(buf) => format!("输入音频路径（Enter 确认 · Esc 取消）：{buf}▏"),
        None => "Tab/↑↓ select · ←→ adjust · Enter start · e input path · q quit".to_string(),
    };
    frame.render_widget(Paragraph::new(hint), chunks[4]);
}

fn main() -> anyhow::Result<()> {
    // args_os：args() 遇到非法 Unicode 的参数（Windows 路径常见）会 panic。
    let input = std::env::args_os().nth(1).map(PathBuf::from);
    let mut app = App::new(input);

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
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
    let _restore = RestoreTerm;
    let mut term = Terminal::new(CrosstermBackend::new(stdout))?;

    run(&mut term, &mut app)
}

fn run(term: &mut Terminal<CrosstermBackend<io::Stdout>>, app: &mut App) -> anyhow::Result<()> {
    loop {
        app.poll();
        term.draw(|f| ui(f, app))?;

        if event::poll(Duration::from_millis(120))? {
            if let Event::Key(k) = event::read()? {
                if k.kind != KeyEventKind::Press {
                    continue;
                }
                // 在 TUI 里编辑输入路径（按 e）
                if app.edit.is_some() {
                    let mut buf = app.edit.take().unwrap();
                    match k.code {
                        KeyCode::Enter => {
                            let s = buf.trim().to_string();
                            if !s.is_empty() {
                                app.input = Some(PathBuf::from(s));
                                app.status = format!(
                                    "Ready: {}",
                                    app.input.as_ref().unwrap().display()
                                );
                            } else {
                                app.status = "路径为空，未更改".to_string();
                            }
                        }
                        KeyCode::Esc => {}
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
                if k.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(k.code, KeyCode::Char('c') | KeyCode::Char('C'))
                {
                    // 运行中退出 = 中断写入；只在空闲时允许。
                    if app.running {
                        app.status = "正在运行…等它完成再退出（Ctrl+C 暂时无效）".to_string();
                        continue;
                    }
                    return Ok(());
                }
                match k.code {
                    KeyCode::Char('q') | KeyCode::Esc => {
                        if app.running {
                            app.status = "正在运行…等它完成再退出（q 暂时无效）".to_string();
                        } else {
                            return Ok(());
                        }
                    }
                    KeyCode::Tab | KeyCode::Down => {
                        app.sel = (app.sel + 1) % app.params.len();
                    }
                    KeyCode::Up => {
                        app.sel = (app.sel + app.params.len() - 1) % app.params.len();
                    }
                    KeyCode::Left => {
                        // 运行中锁住调节：这轮任务用的是启动时的快照，此时改数值
                        // 只会让界面显示的和实际跑的对不上。
                        if !app.running {
                            let p = &mut app.params[app.sel];
                            p.value = (p.value - p.step).max(p.min);
                        }
                    }
                    KeyCode::Right => {
                        if !app.running {
                            let p = &mut app.params[app.sel];
                            p.value = (p.value + p.step).min(p.max);
                        }
                    }
                    KeyCode::Enter => {
                        if !app.running {
                            app.start();
                        }
                    }
                    KeyCode::Char('e') => {
                        if !app.running {
                            app.edit = Some(
                                app.input
                                    .as_ref()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_default(),
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}
