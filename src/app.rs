//! TUI shell. Tabs: Session, Permissions, Settings. The tunnel URL is
//! never rendered. Control characters are shown as visible symbols.

use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Tabs, Wrap};
use ratatui::Frame;

use crate::admission::AgentSeat;
use crate::studio_supervisor::{StudioPhase, StudioStatus};
use crate::tunnel::{TunnelPhase, TunnelStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Session,
    Permissions,
    Settings,
}

impl Tab {
    pub fn title(self) -> &'static str {
        match self {
            Tab::Session => "Session",
            Tab::Permissions => "Permissions",
            Tab::Settings => "Settings",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Tab::Session => Tab::Permissions,
            Tab::Permissions => Tab::Settings,
            Tab::Settings => Tab::Session,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Popup {
    CloudflaredMissing { detail: String },
    LocateCloudflared { input: String, error: String },
    TunnelAlert { message: String },
    AdmissionPending { name: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppAction {
    Quit,
    RetryStudio,
    Kick,
    CopyInvite,
    InstallCloudflared,
    LocateCloudflared,
    DismissPopup,
    LocateSubmit(String),
    AcceptAgent,
    DenyAgent,
}

pub struct App {
    pub tab: Tab,
    pub studio: StudioStatus,
    pub tunnel: TunnelStatus,
    pub agent: AgentSeat,
    pub log_lines: Vec<String>,
    pub log_scroll: usize,
    pub popup: Option<Popup>,
    pub should_quit: bool,
    pub dirty: bool,
    pub app_version: String,
    pub cloudflared_path: String,
    pub cloudflared_version: String,
    pub tab_area: Rect,
    pub button_areas: Vec<(Rect, AppAction)>,
    pub log_area: Rect,
}

impl App {
    pub fn new(app_version: String) -> Self {
        Self {
            tab: Tab::Session,
            studio: StudioStatus::starting(),
            tunnel: TunnelStatus::off(),
            agent: AgentSeat::Waiting,
            log_lines: Vec::new(),
            log_scroll: 0,
            popup: None,
            should_quit: false,
            dirty: true,
            app_version,
            cloudflared_path: "not found".to_owned(),
            cloudflared_version: "unknown".to_owned(),
            tab_area: Rect::default(),
            button_areas: Vec::new(),
            log_area: Rect::default(),
        }
    }

    pub fn push_log(&mut self, line: String) {
        let clean = sanitize_for_terminal(&line);
        self.log_lines.push(clean);
        if self.log_lines.len() > 500 {
            let excess = self.log_lines.len() - 500;
            self.log_lines.drain(0..excess);
        }
        self.log_scroll = self.log_lines.len().saturating_sub(1);
        self.dirty = true;
    }

    pub fn set_studio(&mut self, status: StudioStatus) {
        if self.studio != status {
            self.studio = status;
            self.dirty = true;
        }
    }

    pub fn set_tunnel(&mut self, status: TunnelStatus) {
        if self.tunnel != status {
            self.tunnel = status;
            self.dirty = true;
        }
    }

    /// Sync the agent seat from admission. A pending registration
    /// opens the admission popup as soon as no other popup is in the
    /// way. When the seat is no longer pending (decided, timed out,
    /// or kicked) an admission popup closes itself.
    pub fn set_agent(&mut self, seat: AgentSeat) {
        if self.agent != seat {
            self.agent = seat;
            self.dirty = true;
        }
        match &self.agent {
            AgentSeat::Pending(name) => {
                if self.popup.is_none() {
                    self.popup = Some(Popup::AdmissionPending { name: name.clone() });
                    self.dirty = true;
                }
            }
            AgentSeat::Waiting | AgentSeat::Admitted(_) => {
                if matches!(self.popup, Some(Popup::AdmissionPending { .. })) {
                    self.popup = None;
                    self.dirty = true;
                }
            }
        }
    }

    pub fn switch_tab(&mut self, tab: Tab) {
        self.tab = tab;
        self.dirty = true;
    }

    pub fn scroll_log(&mut self, delta: i32) {
        let max = self.log_lines.len().saturating_sub(1);
        let next = (self.log_scroll as i32 + delta).clamp(0, max as i32) as usize;
        if next != self.log_scroll {
            self.log_scroll = next;
            self.dirty = true;
        }
    }
}

/// Replace control characters with a visible symbol. Never send them
/// to the terminal.
pub fn sanitize_for_terminal(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

pub fn studio_word(phase: &StudioPhase) -> (&'static str, Color) {
    match phase {
        StudioPhase::Up => ("Up", Color::Green),
        StudioPhase::Starting => ("Starting", Color::Yellow),
        StudioPhase::Down => ("Down", Color::Red),
    }
}

pub fn tunnel_word(phase: &TunnelPhase) -> (&'static str, Color) {
    match phase {
        TunnelPhase::Up => ("Up", Color::Green),
        TunnelPhase::Starting => ("Starting", Color::Yellow),
        TunnelPhase::Down => ("Down", Color::Red),
        TunnelPhase::Missing => ("Down", Color::Red),
        TunnelPhase::Off => ("Off", Color::Yellow),
    }
}

/// The Agent status line: always a word plus a colour, and the name
/// sanitized even though admission already rejects control characters.
pub fn agent_line(seat: &AgentSeat) -> Line<'static> {
    match seat {
        AgentSeat::Waiting => Line::from(vec![
            Span::raw("Agent: "),
            Span::styled("Waiting", Style::default().fg(Color::Yellow)),
        ]),
        AgentSeat::Pending(name) => Line::from(vec![
            Span::raw("Agent: "),
            Span::styled("Waiting", Style::default().fg(Color::Yellow)),
            Span::raw(format!(
                " - {} (accept or deny)",
                sanitize_for_terminal(name)
            )),
        ]),
        AgentSeat::Admitted(name) => Line::from(vec![
            Span::raw("Agent: "),
            Span::styled("Admitted", Style::default().fg(Color::Green)),
            Span::raw(format!(" - {}", sanitize_for_terminal(name))),
        ]),
    }
}

pub fn on_key(app: &mut App, code: crossterm::event::KeyCode) -> Option<AppAction> {
    use crossterm::event::KeyCode;
    if let Some(popup) = &app.popup {
        match popup {
            Popup::CloudflaredMissing { .. } => match code {
                KeyCode::Char('i') | KeyCode::Char('I') => {
                    return Some(AppAction::InstallCloudflared);
                }
                KeyCode::Char('l') | KeyCode::Char('L') => {
                    app.popup = Some(Popup::LocateCloudflared {
                        input: String::new(),
                        error: String::new(),
                    });
                    app.dirty = true;
                    return None;
                }
                KeyCode::Char('q') | KeyCode::Char('Q') | KeyCode::Esc => {
                    return Some(AppAction::Quit);
                }
                _ => return None,
            },
            Popup::LocateCloudflared { input, .. } => match code {
                KeyCode::Enter => {
                    return Some(AppAction::LocateSubmit(input.clone()));
                }
                KeyCode::Esc => {
                    app.popup = Some(Popup::CloudflaredMissing {
                        detail: "cloudflared not found.".to_owned(),
                    });
                    app.dirty = true;
                    return None;
                }
                KeyCode::Backspace => {
                    if let Some(Popup::LocateCloudflared { input, .. }) = &mut app.popup {
                        input.pop();
                        app.dirty = true;
                    }
                    return None;
                }
                KeyCode::Char(c) => {
                    if let Some(Popup::LocateCloudflared { input, .. }) = &mut app.popup {
                        input.push(c);
                        app.dirty = true;
                    }
                    return None;
                }
                _ => return None,
            },
            Popup::TunnelAlert { .. } => match code {
                KeyCode::Enter | KeyCode::Esc => {
                    app.popup = None;
                    app.dirty = true;
                    return Some(AppAction::DismissPopup);
                }
                _ => return None,
            },
            Popup::AdmissionPending { .. } => match code {
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    return Some(AppAction::AcceptAgent);
                }
                KeyCode::Char('d') | KeyCode::Char('D') | KeyCode::Esc => {
                    return Some(AppAction::DenyAgent);
                }
                _ => return None,
            },
        }
    }
    match code {
        KeyCode::Tab => {
            app.switch_tab(app.tab.next());
            None
        }
        KeyCode::Char('1') => {
            app.switch_tab(Tab::Session);
            None
        }
        KeyCode::Char('2') => {
            app.switch_tab(Tab::Permissions);
            None
        }
        KeyCode::Char('3') => {
            app.switch_tab(Tab::Settings);
            None
        }
        KeyCode::Char('q') | KeyCode::Char('Q') => Some(AppAction::Quit),
        KeyCode::Char('r') | KeyCode::Char('R') => Some(AppAction::RetryStudio),
        KeyCode::Up => {
            app.scroll_log(-1);
            None
        }
        KeyCode::Down => {
            app.scroll_log(1);
            None
        }
        KeyCode::PageUp => {
            app.scroll_log(-10);
            None
        }
        KeyCode::PageDown => {
            app.scroll_log(10);
            None
        }
        _ => None,
    }
}

pub fn on_mouse(app: &mut App, event: crossterm::event::MouseEvent) -> Option<AppAction> {
    use crossterm::event::{MouseButton, MouseEventKind};
    let (column, row) = (event.column, event.row);
    if app.popup.is_some() {
        return None;
    }
    match event.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if rect_contains(app.tab_area, column, row) {
                let width = app.tab_area.width.max(1) as usize;
                let index = ((column - app.tab_area.x) as usize) * 3 / width;
                let tab = match index {
                    0 => Tab::Session,
                    1 => Tab::Permissions,
                    _ => Tab::Settings,
                };
                app.switch_tab(tab);
                return None;
            }
            for (area, action) in &app.button_areas {
                if rect_contains(*area, column, row) {
                    return Some(action.clone());
                }
            }
            None
        }
        MouseEventKind::ScrollDown => {
            app.scroll_log(1);
            None
        }
        MouseEventKind::ScrollUp => {
            app.scroll_log(-1);
            None
        }
        _ => None,
    }
}

fn rect_contains(area: Rect, column: u16, row: u16) -> bool {
    column >= area.x && column < area.x + area.width && row >= area.y && row < area.y + area.height
}

pub fn render(app: &mut App, frame: &mut Frame) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(0),
            Constraint::Length(3),
        ])
        .split(area);
    app.tab_area = chunks[0];
    let tabs = Tabs::new(vec!["Session", "Permissions", "Settings"])
        .select(match app.tab {
            Tab::Session => 0,
            Tab::Permissions => 1,
            Tab::Settings => 2,
        })
        .block(Block::default().borders(Borders::ALL).title("StudioLeash"));
    frame.render_widget(tabs, chunks[0]);

    match app.tab {
        Tab::Session => render_session(app, frame, chunks[1]),
        Tab::Permissions => render_permissions(frame, chunks[1]),
        Tab::Settings => render_settings(app, frame, chunks[1]),
    }

    let footer = Paragraph::new(
        "Tab switch  1/2/3 tabs  R retry Studio  A/D agent popup  Q quit  Up/Down log",
    )
    .block(Block::default().borders(Borders::ALL).title("Keys"))
    .alignment(Alignment::Center);
    frame.render_widget(footer, chunks[2]);

    if let Some(popup) = &app.popup {
        render_popup(frame, area, popup);
    }
}

fn render_session(app: &mut App, frame: &mut Frame, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(7),
            Constraint::Length(3),
            Constraint::Min(0),
        ])
        .split(area);
    let (studio_text, studio_color) = studio_word(&app.studio.phase);
    let (tunnel_text, tunnel_color) = tunnel_word(&app.tunnel.phase);
    let status_lines = vec![
        Line::from(vec![
            Span::raw("Studio: "),
            Span::styled(studio_text, Style::default().fg(studio_color)),
        ]),
        Line::from(sanitize_for_terminal(&app.studio.detail)),
        Line::from(vec![
            Span::raw("Tunnel: "),
            Span::styled(tunnel_text, Style::default().fg(tunnel_color)),
        ]),
        Line::from(sanitize_for_terminal(&app.tunnel.detail)),
        agent_line(&app.agent),
    ];
    let status = Paragraph::new(status_lines)
        .block(Block::default().borders(Borders::ALL).title("Status"))
        .wrap(Wrap { trim: true });
    frame.render_widget(status, chunks[0]);

    let buttons = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(25),
            Constraint::Percentage(25),
            Constraint::Percentage(25),
            Constraint::Percentage(25),
        ])
        .split(chunks[1]);
    app.button_areas.clear();
    let labels = [
        ("Retry Studio (R)", AppAction::RetryStudio),
        ("Kick", AppAction::Kick),
        ("Copy Invite", AppAction::CopyInvite),
        ("Quit (Q)", AppAction::Quit),
    ];
    for (index, (label, action)) in labels.iter().enumerate() {
        let widget = Paragraph::new(*label)
            .block(Block::default().borders(Borders::ALL))
            .alignment(Alignment::Center);
        frame.render_widget(widget, buttons[index]);
        app.button_areas.push((buttons[index], action.clone()));
    }

    app.log_area = chunks[2];
    let visible: Vec<Line> = app
        .log_lines
        .iter()
        .skip(app.log_scroll)
        .map(|line| Line::from(line.clone()))
        .collect();
    let log = Paragraph::new(visible)
        .block(Block::default().borders(Borders::ALL).title("Log"))
        .wrap(Wrap { trim: false });
    frame.render_widget(log, chunks[2]);
}

fn render_permissions(frame: &mut Frame, area: Rect) {
    let text = Paragraph::new(
        "Permission rules arrive in phase 4.\nTools will appear here as Studio sends them.",
    )
    .block(Block::default().borders(Borders::ALL).title("Permissions"))
    .wrap(Wrap { trim: true });
    frame.render_widget(text, area);
}

fn render_settings(app: &App, frame: &mut Frame, area: Rect) {
    let text = format!(
        "App version: {}\ncloudflared path: {}\ncloudflared version: {}\nSettings arrive in phase 5.",
        app.app_version, app.cloudflared_path, app.cloudflared_version
    );
    let widget = Paragraph::new(text)
        .block(Block::default().borders(Borders::ALL).title("Settings"))
        .wrap(Wrap { trim: true });
    frame.render_widget(widget, area);
}

fn popup_area(area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(30),
            Constraint::Percentage(40),
            Constraint::Percentage(30),
        ])
        .split(area);
    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(20),
            Constraint::Percentage(60),
            Constraint::Percentage(20),
        ])
        .split(vertical[1]);
    horizontal[1]
}

fn render_popup(frame: &mut Frame, area: Rect, popup: &Popup) {
    let rect = popup_area(area);
    let (title, body) = match popup {
        Popup::CloudflaredMissing { detail } => (
            "cloudflared not found",
            format!(
                "{}\n\nInstall (I): download the official release into AppData.\nLocate (L): enter a path.\nQuit (Q): close StudioLeash.",
                sanitize_for_terminal(detail)
            ),
        ),
        Popup::LocateCloudflared { input, error } => (
            "Locate cloudflared",
            format!(
                "Enter the full path to cloudflared.exe, then press Enter.\nEsc goes back.\n\nPath: {}\n{}",
                sanitize_for_terminal(input),
                sanitize_for_terminal(error)
            ),
        ),
        Popup::TunnelAlert { message } => (
            "Tunnel",
            format!("{}\n\nPress Enter to dismiss.", sanitize_for_terminal(message)),
        ),
        Popup::AdmissionPending { name } => (
            "Agent admission",
            format!(
                "Agent \"{}\" wants to join.\n\nAccept (A): admit this agent and close registration.\nDeny (D): refuse this agent and keep the seat free.\n\nIf nobody decides, this request denies itself after the timeout (60 seconds by default).",
                sanitize_for_terminal(name)
            ),
        ),
    };
    let widget = Paragraph::new(body)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(title)
                .style(Style::default().fg(Color::Yellow)),
        )
        .wrap(Wrap { trim: true });
    frame.render_widget(Clear, rect);
    frame.render_widget(widget, rect);
    let _ = Modifier::BOLD;
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    #[test]
    fn sanitize_replaces_control_characters() {
        assert_eq!(sanitize_for_terminal("a\nb\tc"), "a?b?c");
        assert_eq!(sanitize_for_terminal("plain"), "plain");
    }

    #[test]
    fn status_words_have_color_and_word() {
        assert_eq!(studio_word(&StudioPhase::Up), ("Up", Color::Green));
        assert_eq!(studio_word(&StudioPhase::Down), ("Down", Color::Red));
        assert_eq!(
            studio_word(&StudioPhase::Starting),
            ("Starting", Color::Yellow)
        );
        assert_eq!(tunnel_word(&TunnelPhase::Up), ("Up", Color::Green));
        assert_eq!(tunnel_word(&TunnelPhase::Down), ("Down", Color::Red));
    }

    #[test]
    fn keys_switch_tabs_and_quit() {
        let mut app = App::new("0.1.0".to_owned());
        assert_eq!(on_key(&mut app, crossterm::event::KeyCode::Tab), None);
        assert_eq!(app.tab, Tab::Permissions);
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Char('q')),
            Some(AppAction::Quit)
        );
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Char('r')),
            Some(AppAction::RetryStudio)
        );
    }

    #[test]
    fn session_render_shows_status_without_url() {
        let mut app = App::new("0.1.0".to_owned());
        app.studio.phase = StudioPhase::Up;
        app.studio.detail = "Studio up.".to_owned();
        app.tunnel.phase = TunnelPhase::Up;
        app.tunnel.detail = "Tunnel up.".to_owned();
        app.tunnel.url = Some("https://secret.trycloudflare.com".to_owned());
        app.push_log("hello log".to_owned());
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(&mut app, frame))
            .expect("draw");
        let text = format!("{}", terminal.backend());
        assert!(text.contains("Studio"), "{text}");
        assert!(text.contains("Up"), "{text}");
        assert!(text.contains("Tunnel"), "{text}");
        assert!(text.contains("Agent"), "{text}");
        assert!(text.contains("Waiting"), "{text}");
        assert!(text.contains("Kick"), "{text}");
        assert!(text.contains("Copy Invite"), "{text}");
        assert!(text.contains("Quit"), "{text}");
        assert!(!text.contains("trycloudflare.com"), "URL leaked: {text}");
        assert!(!text.contains("secret"), "URL leaked: {text}");
    }

    #[test]
    fn pending_agent_opens_popup_and_decision_keys_resolve_it() {
        let mut app = App::new("0.1.0".to_owned());
        app.set_agent(AgentSeat::Pending("agent-one".to_owned()));
        assert_eq!(
            app.popup,
            Some(Popup::AdmissionPending {
                name: "agent-one".to_owned()
            })
        );
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Char('a')),
            Some(AppAction::AcceptAgent)
        );
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Char('D')),
            Some(AppAction::DenyAgent)
        );
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Esc),
            Some(AppAction::DenyAgent)
        );
        // Once the seat is no longer pending the popup closes itself.
        app.set_agent(AgentSeat::Admitted("agent-one".to_owned()));
        assert_eq!(app.popup, None);
    }

    #[test]
    fn pending_popup_waits_behind_another_popup() {
        let mut app = App::new("0.1.0".to_owned());
        app.popup = Some(Popup::TunnelAlert {
            message: "Tunnel URL changed.".to_owned(),
        });
        app.set_agent(AgentSeat::Pending("agent-one".to_owned()));
        assert!(matches!(app.popup, Some(Popup::TunnelAlert { .. })));
        app.popup = None;
        app.set_agent(AgentSeat::Pending("agent-one".to_owned()));
        assert!(matches!(app.popup, Some(Popup::AdmissionPending { .. })));
    }

    #[test]
    fn admitted_and_pending_names_render_sanitized() {
        let mut app = App::new("0.1.0".to_owned());
        app.set_agent(AgentSeat::Pending("bad\nname".to_owned()));
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(&mut app, frame))
            .expect("draw");
        let text = format!("{}", terminal.backend());
        assert!(text.contains("bad?name"), "{text}");
        assert!(text.contains("Accept (A)"), "{text}");
        assert!(text.contains("Deny (D)"), "{text}");
    }

    #[test]
    fn permissions_tab_is_named() {
        assert_eq!(Tab::Permissions.title(), "Permissions");
        assert_eq!(Tab::Session.title(), "Session");
        assert_eq!(Tab::Settings.title(), "Settings");
    }
}
