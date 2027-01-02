//! TUI shell. Tabs: Session, Permissions, Settings. The tunnel URL is
//! never rendered. Control characters, invisible characters, and
//! bidirectional formatting characters are shown as visible symbols.

use std::time::{Duration, Instant};

use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Tabs, Wrap};
use ratatui::Frame;

use crate::admission::AgentSeat;
use crate::approval::{countdown_text, input_ignored, PendingApproval};
use crate::log_view::{CallRecord, DetailLine, DetailView, LogHistory, RecordStore};
use crate::markup;
use crate::permissions::{Rule, RuleStore};
use crate::settings::Settings;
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

/// The approval popup. `opened_at` is when the popup appeared, so its
/// first half second of input is ignored and a stray keypress cannot
/// approve a tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalPopup {
    pub request: PendingApproval,
    pub opened_at: Instant,
    pub view: DetailView,
    /// Last countdown shown, so a ticking clock only redraws when the
    /// second changes.
    pub shown_countdown: String,
}

impl ApprovalPopup {
    /// The approval view for the pending request. A line marked as Luau
    /// is highlighted, and scrolling keeps the popup's place in the
    /// request when the countdown ticks.
    fn view_for(request: &PendingApproval, countdown: &str) -> DetailView {
        let arguments: Vec<DetailLine> = request
            .arguments
            .iter()
            .enumerate()
            .map(|(index, text)| DetailLine {
                text: text.clone(),
                luau: request.luau_lines.contains(&index),
            })
            .collect();
        DetailView::for_approval(&request.tool, &arguments, countdown, APPROVAL_NOTE)
    }
}

const APPROVAL_NOTE: &str = "Allow (A) runs this exact call. Deny (D) refuses it. Keys are ignored for a moment after the popup opens, and Allow opens once every line has been on screen.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Popup {
    CloudflaredMissing {
        detail: String,
    },
    LocateCloudflared {
        input: String,
        error: String,
    },
    TunnelAlert {
        message: String,
    },
    AdmissionPending {
        name: String,
    },
    Approval(ApprovalPopup),
    /// A log entry opened in the detail view, with Copy and Back.
    LogDetail(DetailView),
    /// Asked once, on the first ever launch: check for updates?
    FirstLaunch,
    /// A newer release exists. Install now (I) or later (L).
    UpdateAvailable {
        version: String,
    },
    /// Installing would end a live agent session. Ask before doing it.
    ConfirmInstall {
        version: String,
    },
}

/// Rows on the Settings tab, top to bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingRow {
    AutoUpdate,
    AskTimeout,
    SaveLogs,
    CopyInvite,
    CheckForUpdates,
}

pub const SETTING_ROWS: [SettingRow; 5] = [
    SettingRow::AutoUpdate,
    SettingRow::AskTimeout,
    SettingRow::SaveLogs,
    SettingRow::CopyInvite,
    SettingRow::CheckForUpdates,
];

/// What the updater is doing, for the Settings tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    UpToDate,
    Available(String),
    Installing,
    Failed(String),
}

impl UpdateStatus {
    pub fn label(&self) -> String {
        match self {
            Self::Idle => "not checked this run".to_owned(),
            Self::Checking => "checking GitHub".to_owned(),
            Self::UpToDate => "up to date".to_owned(),
            Self::Available(version) => format!("version {version} is available"),
            Self::Installing => "installing".to_owned(),
            Self::Failed(reason) => format!("failed: {reason}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppAction {
    Quit,
    /// Reconnect to Studio from scratch. This is also how the user
    /// releases the one-call gate after a call timed out while
    /// Studio is still running it (RT-04).
    ReconnectStudio,
    Kick,
    CopyInvite,
    InstallCloudflared,
    LocateCloudflared,
    DismissPopup,
    LocateSubmit(String),
    AcceptAgent,
    DenyAgent,
    ApproveCall,
    DenyCall,
    CopyDetail,
    BackFromDetail,
    CycleRule(String),
    SetAllRules(Rule),
    OpenLogEntry(u64),
    FirstLaunchAnswer(bool),
    SettingActivate(SettingRow),
    CheckForUpdates,
    InstallUpdate,
    ConfirmInstall,
}

/// One row on the Permissions tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRow {
    pub tool: String,
    pub rule: Rule,
}

pub struct App {
    pub tab: Tab,
    pub studio: StudioStatus,
    pub tunnel: TunnelStatus,
    pub agent: AgentSeat,
    pub log: LogHistory,
    pub records: RecordStore,
    /// Absolute index of the selected log line, when the selection is
    /// not following the newest line.
    pub log_selected: Option<usize>,
    pub log_follow: bool,
    pub popup: Option<Popup>,
    pub should_quit: bool,
    pub dirty: bool,
    pub app_version: String,
    pub cloudflared_path: String,
    pub cloudflared_version: String,
    pub permission_rows: Vec<PermissionRow>,
    pub permission_selected: usize,
    /// First permission row drawn, so a list longer than the window can
    /// be scrolled through and every row can be reached.
    pub permission_window_start: usize,
    /// Rows the list can show, set by the last render.
    pub permission_visible_rows: usize,
    /// Line about the rules file: missing, corrupt, or unsaved.
    pub permission_note: Option<String>,
    pub tab_area: Rect,
    pub button_areas: Vec<(Rect, AppAction)>,
    pub log_area: Rect,
    /// Absolute index of the first log line drawn, so a mouse click maps
    /// to the line a person actually sees.
    pub log_window_start: usize,
    pub permission_rows_area: Rect,
    pub permission_all_area: Rect,
    /// Settings as last saved. Kept here so the tab can draw them.
    pub settings: Settings,
    /// Line about the settings file: corrupt, or a save that failed.
    pub settings_note: Option<String>,
    pub settings_selected: usize,
    pub update_status: UpdateStatus,
    /// Log lines waiting to be written to the saved log file. Only
    /// filled while "Save Logs To File" is on.
    saved_queue: Vec<String>,
    /// Status text of a call Studio is still running after its wait
    /// ended (a timeout or a kick), so the Session tab can show it
    /// is still running instead of looking idle (RT-04, RT-05).
    pub running_call: Option<String>,
}

impl App {
    pub fn new(app_version: String) -> Self {
        Self {
            tab: Tab::Session,
            studio: StudioStatus::starting(),
            tunnel: TunnelStatus::off(),
            agent: AgentSeat::Waiting,
            log: LogHistory::new(),
            records: RecordStore::new(),
            log_selected: None,
            log_follow: true,
            popup: None,
            should_quit: false,
            dirty: true,
            app_version,
            cloudflared_path: "not found".to_owned(),
            cloudflared_version: "unknown".to_owned(),
            permission_rows: Vec::new(),
            permission_selected: 0,
            permission_window_start: 0,
            permission_visible_rows: 0,
            permission_note: None,
            tab_area: Rect::default(),
            button_areas: Vec::new(),
            log_area: Rect::default(),
            log_window_start: 0,
            permission_rows_area: Rect::default(),
            permission_all_area: Rect::default(),
            settings: Settings::default(),
            settings_note: None,
            settings_selected: 0,
            update_status: UpdateStatus::Idle,
            saved_queue: Vec::new(),
            running_call: None,
        }
    }

    /// Copy the saved settings into the app. Turning log saving off
    /// drops any lines still waiting to be written.
    pub fn set_settings(&mut self, settings: &Settings, note: Option<&str>) {
        self.settings = settings.clone();
        self.settings_note = note.map(str::to_owned);
        if !settings.save_logs_to_file {
            self.saved_queue.clear();
        }
        self.dirty = true;
    }

    /// Lines to write to the saved log now. Empty unless saving is on.
    pub fn take_saved_lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.saved_queue)
    }

    /// True while an agent is admitted, so quitting or updating would
    /// end a session someone is using.
    pub fn live_session(&self) -> bool {
        matches!(self.agent, AgentSeat::Admitted(_))
    }

    /// Add a plain log line. Terminal-safe before it is stored.
    pub fn push_log(&mut self, line: String) {
        if self.settings.save_logs_to_file {
            self.saved_queue.push(line.clone());
        }
        self.log.push(line, None);
        self.dirty = true;
    }

    /// Add a tool call to the log and the detail store, together.
    pub fn push_call(&mut self, record: CallRecord) {
        let summary = record.summary.clone();
        if self.settings.save_logs_to_file {
            self.saved_queue.push(summary.clone());
        }
        let id = self.records.push(record);
        self.log.push(summary, Some(id));
        self.dirty = true;
    }

    /// Refresh the Permissions tab from the rules store.
    pub fn set_rules(&mut self, store: &RuleStore) {
        let rows: Vec<PermissionRow> = store
            .tools()
            .into_iter()
            .map(|(tool, rule)| PermissionRow { tool, rule })
            .collect();
        let note = match (store.file_state(), store.error()) {
            (_, Some(error)) => Some(error.to_owned()),
            (crate::permissions::FileState::Missing, None) => Some(
                "No rules file yet. New tools start at Ask. Save a rule to keep it.".to_owned(),
            ),
            _ => None,
        };
        if rows != self.permission_rows || note != self.permission_note {
            self.permission_rows = rows;
            self.permission_note = note;
            if self.permission_selected >= self.permission_rows.len() {
                self.permission_selected = self.permission_rows.len().saturating_sub(1);
            }
            self.dirty = true;
        }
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
    /// or kicked) an admission popup closes itself. A waiting approval
    /// closes itself the same way when kick cancels it.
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

    /// Sync the waiting approval from the approval queue. A new request
    /// opens the popup with the request text it will actually run.
    pub fn set_approval(&mut self, waiting: Option<(PendingApproval, Duration)>) {
        match waiting {
            Some((request, remaining)) => {
                let already_shown = matches!(
                    &self.popup,
                    Some(Popup::Approval(popup)) if popup.request.id == request.id
                );
                // A waiting approval opens the popup as soon as no other
                // popup is in the way. Another popup on top does not
                // lose the request: the next sync opens it.
                if self.popup.is_some() && !already_shown {
                    return;
                }
                if !already_shown {
                    let countdown = countdown_text(remaining);
                    let view = ApprovalPopup::view_for(&request, &countdown);
                    self.popup = Some(Popup::Approval(ApprovalPopup {
                        request,
                        opened_at: Instant::now(),
                        view,
                        shown_countdown: countdown,
                    }));
                    self.dirty = true;
                } else if let Some(Popup::Approval(popup)) = &mut self.popup {
                    // Tick the countdown, redrawing only when the shown
                    // second changes. The scroll and the "end was on
                    // screen" state carry over, so a tick does not send
                    // the reader back to the top or re-lock Allow.
                    let countdown = countdown_text(remaining);
                    if countdown != popup.shown_countdown {
                        popup.shown_countdown = countdown.clone();
                        let mut view = ApprovalPopup::view_for(&popup.request, &countdown);
                        view.scroll = popup.view.scroll;
                        view.rows = popup.view.rows;
                        view.visible_rows = popup.view.visible_rows;
                        view.saw_end = popup.view.saw_end;
                        popup.view = view;
                        self.dirty = true;
                    }
                }
            }
            None => {
                if matches!(self.popup, Some(Popup::Approval(_))) {
                    self.popup = None;
                    self.dirty = true;
                }
            }
        }
    }

    /// True while the approval popup is still ignoring input.
    pub fn approval_ignoring_input(&self, now: Instant) -> bool {
        match &self.popup {
            Some(Popup::Approval(popup)) => input_ignored(popup.opened_at, now),
            _ => false,
        }
    }

    pub fn switch_tab(&mut self, tab: Tab) {
        self.tab = tab;
        self.dirty = true;
    }

    /// Move the log selection. The selection follows the newest line
    /// until the user moves it, and clamps to what is still stored.
    pub fn scroll_log(&mut self, delta: i32) {
        let Some(last) = self.log.last_index() else {
            return;
        };
        let first = self.log.first_index();
        let current = self.selected_log_index().unwrap_or(last);
        let next = (current as i64 + i64::from(delta)).clamp(first as i64, last as i64) as usize;
        self.log_follow = next == last;
        self.log_selected = if self.log_follow { None } else { Some(next) };
        self.dirty = true;
    }

    /// The selected log line, clamped into the stored range.
    pub fn selected_log_index(&self) -> Option<usize> {
        let last = self.log.last_index()?;
        if self.log_follow {
            return Some(last);
        }
        let first = self.log.first_index();
        Some(self.log_selected.unwrap_or(last).clamp(first, last))
    }

    /// Move the Permissions tab selection.
    pub fn move_permission_selection(&mut self, delta: i32) {
        if self.permission_rows.is_empty() {
            return;
        }
        let max = self.permission_rows.len() - 1;
        let next = (self.permission_selected as i32 + delta).clamp(0, max as i32) as usize;
        if next != self.permission_selected {
            self.permission_selected = next;
            self.dirty = true;
        }
    }

    /// Scroll the Permissions list without moving the selection, for
    /// the mouse wheel.
    pub fn scroll_permissions(&mut self, delta: i32) {
        let max = self
            .permission_rows
            .len()
            .saturating_sub(self.permission_visible_rows.max(1));
        let next = (self.permission_window_start as i32 + delta).clamp(0, max as i32) as usize;
        if next != self.permission_window_start {
            self.permission_window_start = next;
            self.dirty = true;
        }
    }

    /// The tool whose rule a key press would change, if any.
    pub fn selected_tool(&self) -> Option<String> {
        self.permission_rows
            .get(self.permission_selected)
            .map(|row| row.tool.clone())
    }
}

/// Replace every character the terminal could act on or that is
/// invisible, including in agent names. Never returns one raw.
pub fn sanitize_for_terminal(text: &str) -> String {
    markup::sanitize(text)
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

pub fn rule_word(rule: Rule) -> (&'static str, Color) {
    match rule {
        Rule::Allow => ("Allow", Color::Green),
        Rule::Ask => ("Ask", Color::Yellow),
        Rule::Deny => ("Deny", Color::Red),
    }
}

/// The Agent status line: always a word plus a colour, and the name
/// sanitized even though admission already rejects unsafe characters.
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
                        if !markup::is_unsafe_char(c) {
                            input.push(c);
                            app.dirty = true;
                        }
                    }
                    return None;
                }
                _ => return None,
            },
            Popup::FirstLaunch => match code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    app.popup = None;
                    app.dirty = true;
                    return Some(AppAction::FirstLaunchAnswer(true));
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    app.popup = None;
                    app.dirty = true;
                    return Some(AppAction::FirstLaunchAnswer(false));
                }
                _ => return None,
            },
            Popup::UpdateAvailable { .. } => match code {
                KeyCode::Char('i') | KeyCode::Char('I') => {
                    app.popup = None;
                    app.dirty = true;
                    return Some(AppAction::InstallUpdate);
                }
                KeyCode::Char('l') | KeyCode::Char('L') | KeyCode::Esc => {
                    app.popup = None;
                    app.dirty = true;
                    return Some(AppAction::DismissPopup);
                }
                _ => return None,
            },
            Popup::ConfirmInstall { .. } => match code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    app.popup = None;
                    app.dirty = true;
                    return Some(AppAction::ConfirmInstall);
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    app.popup = None;
                    app.dirty = true;
                    return Some(AppAction::DismissPopup);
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
            Popup::Approval(popup) => {
                // The popup ignores input for its first half second, so
                // a keypress meant for something else cannot approve.
                if input_ignored(popup.opened_at, Instant::now()) {
                    return None;
                }
                match code {
                    KeyCode::Char('a') | KeyCode::Char('A') => {
                        // Allow waits until every line has been on screen,
                        // so a request that scrolls is never approved
                        // unseen. Deny is always available.
                        match &app.popup {
                            Some(Popup::Approval(popup)) if popup.view.saw_end => {
                                return Some(AppAction::ApproveCall);
                            }
                            _ => return None,
                        }
                    }
                    KeyCode::Char('d') | KeyCode::Char('D') | KeyCode::Esc => {
                        return Some(AppAction::DenyCall);
                    }
                    KeyCode::Char('c') | KeyCode::Char('C') => {
                        return Some(AppAction::CopyDetail);
                    }
                    other => {
                        if scroll_detail_key(app, other) {
                            app.dirty = true;
                        }
                        return None;
                    }
                }
            }
            Popup::LogDetail(_) => match code {
                KeyCode::Esc | KeyCode::Backspace => {
                    app.popup = None;
                    app.dirty = true;
                    return Some(AppAction::BackFromDetail);
                }
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    return Some(AppAction::CopyDetail);
                }
                other => {
                    if scroll_detail_key(app, other) {
                        app.dirty = true;
                    }
                    return None;
                }
            },
        }
    }
    if app.tab == Tab::Settings {
        match code {
            KeyCode::Up => {
                app.settings_selected = app.settings_selected.saturating_sub(1);
                app.dirty = true;
                return None;
            }
            KeyCode::Down => {
                app.settings_selected = (app.settings_selected + 1).min(SETTING_ROWS.len() - 1);
                app.dirty = true;
                return None;
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                let row = SETTING_ROWS[app.settings_selected.min(SETTING_ROWS.len() - 1)];
                return Some(AppAction::SettingActivate(row));
            }
            _ => {}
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
        KeyCode::Char('r') | KeyCode::Char('R') => Some(AppAction::ReconnectStudio),
        KeyCode::Enter => {
            if app.tab == Tab::Session {
                open_selected_log(app)
            } else {
                None
            }
        }
        KeyCode::Up => {
            if app.tab == Tab::Permissions {
                app.move_permission_selection(-1);
            } else {
                app.scroll_log(-1);
            }
            None
        }
        KeyCode::Down => {
            if app.tab == Tab::Permissions {
                app.move_permission_selection(1);
            } else {
                app.scroll_log(1);
            }
            None
        }
        KeyCode::PageUp => {
            if app.tab == Tab::Permissions {
                app.move_permission_selection(-(app.permission_visible_rows.max(1) as i32));
            } else {
                app.scroll_log(-10);
            }
            None
        }
        KeyCode::PageDown => {
            if app.tab == Tab::Permissions {
                app.move_permission_selection(app.permission_visible_rows.max(1) as i32);
            } else {
                app.scroll_log(10);
            }
            None
        }
        KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') => {
            if app.tab == Tab::Permissions {
                cycle_selected_rule(app)
            } else {
                None
            }
        }
        KeyCode::Char('s') | KeyCode::Char('S') => {
            if app.tab == Tab::Permissions {
                Some(AppAction::SetAllRules(Rule::next_set_all(app)))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Scroll whichever detail view is open, by wrapped rows. Up and Down
/// move one row, PageUp and PageDown one screen, and Home and End jump
/// to the top and the bottom.
/// The detail view on screen, whichever popup owns it.
fn detail_view_mut(app: &mut App) -> Option<&mut DetailView> {
    match &mut app.popup {
        Some(Popup::Approval(popup)) => Some(&mut popup.view),
        Some(Popup::LogDetail(view)) => Some(view),
        _ => None,
    }
}

fn scroll_detail_key(app: &mut App, code: crossterm::event::KeyCode) -> bool {
    use crossterm::event::KeyCode;
    let Some(view) = detail_view_mut(app) else {
        return false;
    };
    let page = view.page() as i32;
    let before = view.scroll;
    match code {
        KeyCode::Up => view.scroll_by(-1),
        KeyCode::Down => view.scroll_by(1),
        KeyCode::PageUp => view.scroll_by(-page),
        KeyCode::PageDown => view.scroll_by(page),
        KeyCode::Home => view.scroll = 0,
        KeyCode::End => {
            let max = view.max_scroll();
            view.scroll = max;
        }
        _ => return false,
    }
    view.scroll != before
}

fn cycle_selected_rule(app: &App) -> Option<AppAction> {
    app.selected_tool().map(AppAction::CycleRule)
}

/// Open the selected log entry in the detail view, when it has a call
/// behind it. Plain lines open nothing.
fn open_selected_log(app: &mut App) -> Option<AppAction> {
    let index = app.selected_log_index()?;
    let entry = app.log.get(index)?;
    let call = entry.call?;
    let record = app.records.get(call)?.clone();
    let view = DetailView::for_call(&record, &record.summary);
    app.popup = Some(Popup::LogDetail(view));
    app.dirty = true;
    Some(AppAction::OpenLogEntry(call))
}

impl Rule {
    /// The rule Set All would apply: the one after the rule of the
    /// selected row, so repeated presses walk the three values.
    fn next_set_all(app: &App) -> Rule {
        app.permission_rows
            .first()
            .map(|row| row.rule.next())
            .unwrap_or(Rule::Allow)
    }
}

pub fn on_mouse(app: &mut App, event: crossterm::event::MouseEvent) -> Option<AppAction> {
    use crossterm::event::{MouseButton, MouseEventKind};
    let (column, row) = (event.column, event.row);
    if app.popup.is_some() {
        // A detail view scrolls with the wheel. Scrolling decides
        // nothing, so the popup's input grace period does not apply to
        // it: it cannot approve a call.
        let delta = match event.kind {
            MouseEventKind::ScrollDown => 1,
            MouseEventKind::ScrollUp => -1,
            _ => 0,
        };
        if delta != 0 {
            if let Some(view) = detail_view_mut(app) {
                view.scroll_by(delta);
                app.dirty = true;
            }
        }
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
            if app.tab == Tab::Permissions {
                if rect_contains(app.permission_all_area, column, row) {
                    return Some(AppAction::SetAllRules(Rule::next_set_all(app)));
                }
                if rect_contains(app.permission_rows_area, column, row) {
                    // Row 0 is the top border, so the first text row is 1.
                    let offset = (row.saturating_sub(app.permission_rows_area.y + 1)) as usize;
                    let index = app.permission_window_start + offset;
                    if offset < app.permission_visible_rows && index < app.permission_rows.len() {
                        app.permission_selected = index;
                        app.dirty = true;
                        return cycle_selected_rule(app);
                    }
                }
                return None;
            }
            if app.tab == Tab::Session && rect_contains(app.log_area, column, row) {
                // Row 0 is the top border, so the first text line is 1.
                let offset = (row.saturating_sub(app.log_area.y + 1)) as i64;
                let want = app.log_window_start as i64 + offset;
                let last = app.log.last_index().unwrap_or(0) as i64;
                let first = app.log.first_index() as i64;
                if want >= first && want <= last {
                    app.log_follow = want as usize == last as usize;
                    app.log_selected = if app.log_follow {
                        None
                    } else {
                        Some(want as usize)
                    };
                    app.dirty = true;
                    return open_selected_log(app);
                }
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
            if app.tab == Tab::Permissions {
                app.scroll_permissions(1);
            } else {
                app.scroll_log(1);
            }
            None
        }
        MouseEventKind::ScrollUp => {
            if app.tab == Tab::Permissions {
                app.scroll_permissions(-1);
            } else {
                app.scroll_log(-1);
            }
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
        Tab::Permissions => render_permissions(app, frame, chunks[1]),
        Tab::Settings => render_settings(app, frame, chunks[1]),
    }

    let footer = Paragraph::new(
        "Tab switch  1/2/3 tabs  Up/Down select  PageUp/PageDown page  Enter open  Left/Right or Space cycle rule  S set all  A allow D deny in popups  C copy  Esc back  Q quit",
    )
    .block(Block::default().borders(Borders::ALL).title("Keys"))
    .alignment(Alignment::Center);
    frame.render_widget(footer, chunks[2]);

    if let Some(popup) = &mut app.popup {
        render_popup(frame, area, popup);
    }
}

fn render_session(app: &mut App, frame: &mut Frame, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(8),
            Constraint::Length(3),
            Constraint::Min(0),
        ])
        .split(area);
    let (studio_text, studio_color) = studio_word(&app.studio.phase);
    let (tunnel_text, tunnel_color) = tunnel_word(&app.tunnel.phase);
    let mut status_lines = vec![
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
    if let Some(running) = &app.running_call {
        // A call Studio is still running after its wait ended stays
        // visible here, with how to release its gate (RT-04, RT-05).
        status_lines.push(Line::from(vec![
            Span::raw("Call: "),
            Span::styled(
                sanitize_for_terminal(running),
                Style::default().fg(Color::Yellow),
            ),
        ]));
    }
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
        ("Reconnect Studio (R)", AppAction::ReconnectStudio),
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
    let selected = app.selected_log_index();
    // Draw a window of lines that ends at the selection, so the newest
    // line is always visible and the window is what a click maps to.
    let height = chunks[2].height.saturating_sub(2).max(1) as usize;
    let first_index = app.log.first_index();
    let window_start = selected
        .map(|selected| selected.saturating_sub(height - 1).max(first_index))
        .unwrap_or(first_index);
    app.log_window_start = window_start;
    let visible: Vec<Line> = app
        .log
        .entries()
        .skip(window_start.saturating_sub(first_index))
        .take(height)
        .map(|(index, entry)| {
            let text = if Some(index) == selected {
                format!("> {}", entry.text)
            } else {
                format!("  {}", entry.text)
            };
            if Some(index) == selected {
                Line::from(Span::styled(text, Style::default().fg(Color::Cyan)))
            } else {
                Line::from(Span::raw(text))
            }
        })
        .collect();
    let log = Paragraph::new(visible)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("Log (Up/Down select, Enter open)"),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(log, chunks[2]);
}

fn render_permissions(app: &mut App, frame: &mut Frame, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(0),
            Constraint::Length(3),
        ])
        .split(area);

    let all_rule = Rule::next_set_all(app);
    let all_area = chunks[2];
    app.permission_all_area = all_area;
    let all_label = format!("Set all known tools to {} (S)", all_rule.label());
    frame.render_widget(
        Paragraph::new(all_label)
            .block(Block::default().borders(Borders::ALL))
            .alignment(Alignment::Center),
        all_area,
    );

    if app.permission_rows.is_empty() {
        app.permission_rows_area = Rect::default();
        let text = "No tools yet. Tools appear here as Studio sends them, and each starts at Ask.";
        let hint = app
            .permission_note
            .clone()
            .unwrap_or_else(|| "No rules file yet.".to_owned());
        let widget = Paragraph::new(format!(
            "{}\n\n{}",
            sanitize_for_terminal(text),
            sanitize_for_terminal(&hint)
        ))
        .block(Block::default().borders(Borders::ALL).title("Permissions"))
        .wrap(Wrap { trim: true });
        frame.render_widget(widget, chunks[1]);
        return;
    }

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(0)])
        .split(chunks[1]);
    app.permission_rows_area = rows[1];

    let note = match &app.permission_note {
        Some(note) => sanitize_for_terminal(note),
        None => {
            "Click or press Left/Right to cycle a rule. Rules are saved as you set them.".to_owned()
        }
    };
    frame.render_widget(
        Paragraph::new(note)
            .block(Block::default().borders(Borders::ALL).title("Rules"))
            .wrap(Wrap { trim: true }),
        rows[0],
    );

    // The list scrolls, so a tool past the window height is still
    // reachable with the keyboard or the mouse. The window follows the
    // selection and never leaves it off screen.
    let visible = rows[1].height.saturating_sub(2).max(1) as usize;
    app.permission_visible_rows = visible;
    let total = app.permission_rows.len();
    let max_start = total.saturating_sub(visible);
    if app.permission_window_start > max_start {
        app.permission_window_start = max_start;
    }
    if app.permission_selected < app.permission_window_start {
        app.permission_window_start = app.permission_selected;
    } else if app.permission_selected >= app.permission_window_start + visible {
        app.permission_window_start = app.permission_selected + 1 - visible;
    }
    if app.permission_window_start > max_start {
        app.permission_window_start = max_start;
    }
    let start = app.permission_window_start;
    let lines: Vec<Line> = app
        .permission_rows
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .map(|(index, row)| {
            let (word, color) = rule_word(row.rule);
            let marker = if index == app.permission_selected {
                "> "
            } else {
                "  "
            };
            Line::from(vec![
                // Tool names are encoded faithfully here (RT-11):
                // two tools whose names differ only in an unsafe
                // character are separate rows and must not look like
                // the same row twice.
                Span::raw(format!(
                    "{marker}{} ",
                    markup::escape_display_name(&row.tool)
                )),
                Span::styled(word, Style::default().fg(color)),
            ])
        })
        .collect();
    let title = if total > visible {
        format!(
            "Tools {}-{} of {}",
            start + 1,
            (start + visible).min(total),
            total
        )
    } else {
        "Tools".to_owned()
    };
    let list = Paragraph::new(lines)
        .block(Block::default().borders(Borders::ALL).title(title))
        .wrap(Wrap { trim: false });
    frame.render_widget(list, rows[1]);
}

fn render_settings(app: &App, frame: &mut Frame, area: Rect) {
    let on_off = |value: bool| if value { "on" } else { "off" };
    let row_text = |row: SettingRow| match row {
        SettingRow::AutoUpdate => format!(
            "Auto Update: {} (checks at startup)",
            on_off(app.settings.auto_update)
        ),
        SettingRow::AskTimeout => format!(
            "Ask Timeout: {} seconds (capped at 60; applies at next start)",
            app.settings.ask_timeout_secs
        ),
        SettingRow::SaveLogs => format!(
            "Save Logs To File: {} (no keys or tunnel URL)",
            on_off(app.settings.save_logs_to_file)
        ),
        SettingRow::CopyInvite => format!(
            "Copy Invite On Start: {}",
            on_off(app.settings.copy_invite_on_start)
        ),
        SettingRow::CheckForUpdates => {
            if let UpdateStatus::Available(version) = &app.update_status {
                format!("Install Update {version}")
            } else {
                "Check For Updates".to_owned()
            }
        }
    };
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (index, row) in SETTING_ROWS.iter().enumerate() {
        let selected = index == app.settings_selected;
        let marker = if selected { "> " } else { "  " };
        let style = if selected {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default()
        };
        lines.push(Line::from(Span::styled(
            format!("{marker}{}", row_text(*row)),
            style,
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(format!(
        "App version: {}",
        sanitize_for_terminal(&app.app_version)
    )));
    lines.push(Line::from(format!(
        "cloudflared path: {}",
        sanitize_for_terminal(&app.cloudflared_path)
    )));
    lines.push(Line::from(format!(
        "cloudflared version: {}",
        sanitize_for_terminal(&app.cloudflared_version)
    )));
    lines.push(Line::from(format!(
        "Updates: {}",
        app.update_status.label()
    )));
    if let Some(note) = &app.settings_note {
        lines.push(Line::from(sanitize_for_terminal(note)));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(
        "Up/Down choose a row. Enter or Space changes it. Updates are checked at startup or when you press Check For Updates. Installing ends a live session after a warning.",
    ));
    let widget = Paragraph::new(lines)
        .block(Block::default().borders(Borders::ALL).title("Settings"))
        .wrap(Wrap { trim: true });
    frame.render_widget(widget, area);
}

fn popup_area(area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(15),
            Constraint::Percentage(70),
            Constraint::Percentage(15),
        ])
        .split(area);
    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(10),
            Constraint::Percentage(80),
            Constraint::Percentage(10),
        ])
        .split(vertical[1]);
    horizontal[1]
}

fn render_detail_view(frame: &mut Frame, area: Rect, view: &mut DetailView) {
    let rect = popup_area(area);
    // The popup has a border, one blank row, and a footer row, so the
    // body gets what is left. Wrapping is done by the view itself, one
    // row per screen row, which is what lets a scroll of one move one
    // row and what lets the tests check the real drawn output.
    let inner_width = rect.width.saturating_sub(2).max(1);
    let body_height = rect.height.saturating_sub(4).max(1);
    let body = view.body(inner_width, body_height);

    let mut text: Vec<Line> = body;
    while text.len() < body_height as usize {
        text.push(Line::from(""));
    }
    text.push(Line::from(""));
    if view.approval {
        let allow = if view.saw_end {
            "A allow"
        } else {
            "A allow (scroll to the end)"
        };
        text.push(Line::from(vec![
            Span::styled(allow, Style::default().fg(Color::Yellow)),
            Span::styled(
                "  D deny  C copy  Up/Down/PageUp/PageDown scroll",
                Style::default().fg(Color::Yellow),
            ),
        ]));
    } else {
        text.push(Line::from(Span::styled(
            "C copy  Esc back  Up/Down/PageUp/PageDown scroll",
            Style::default().fg(Color::Yellow),
        )));
    }
    let title = if view.more_above() {
        format!("{} (more above)", view.title)
    } else {
        view.title.clone()
    };
    let widget = Paragraph::new(text)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(title)
                .style(Style::default().fg(Color::Yellow)),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(Clear, rect);
    frame.render_widget(widget, rect);

    // A marker in the bottom border says when lines are still hidden
    // below, so a long request never looks like it ends at the border.
    if view.more_below() {
        let hint = " more below ";
        let hint_width = hint.chars().count() as u16;
        if rect.width > hint_width + 2 && rect.height > 0 {
            let at = Rect {
                x: rect.x + rect.width.saturating_sub(hint_width + 1),
                y: rect.y + rect.height.saturating_sub(1),
                width: hint_width,
                height: 1,
            };
            frame.render_widget(
                Paragraph::new(hint).style(Style::default().fg(Color::Yellow)),
                at,
            );
        }
    }
}

fn render_popup(frame: &mut Frame, area: Rect, popup: &mut Popup) {
    match popup {
        Popup::Approval(approval) => {
            render_detail_view(frame, area, &mut approval.view);
            return;
        }
        Popup::LogDetail(view) => {
            render_detail_view(frame, area, view);
            return;
        }
        _ => {}
    }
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
        Popup::FirstLaunch => (
            "Updates",
            "Check for updates when StudioLeash starts?\n\nYes (Y): check at each start and ask before installing. Updates are never installed without asking.\nNo (N): keep checking off. You can still press Check For Updates in Settings.\n\nYou can change this later in Settings.".to_owned(),
        ),
        Popup::UpdateAvailable { version } => (
            "Update available",
            format!(
                "StudioLeash {} is available. You run {}.\n\nInstall (I): download, check the SHA-256, install, then open the new version.\nLater (L): keep this version.",
                sanitize_for_terminal(version),
                crate::VERSION
            ),
        ),
        Popup::ConfirmInstall { version } => (
            "End the live session?",
            format!(
                "Installing {} closes StudioLeash. A live agent session ends: the tunnel closes, and the agent must join again with the new invite.\n\nInstall now (Y) or keep this session (N).",
                sanitize_for_terminal(version)
            ),
        ),
        Popup::Approval(_) | Popup::LogDetail(_) => return,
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval::{ApprovalDecision, ApprovalOutcome, ApprovalQueue, ASK_TIMEOUT_CAP};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn approval_request(id: u64) -> PendingApproval {
        PendingApproval {
            id,
            tool: "execute_luau".to_owned(),
            arguments: vec![
                "{".to_owned(),
                "  \"code\":".to_owned(),
                "    local part = Instance.new(\"Part\")".to_owned(),
                "    print('hi')".to_owned(),
                "}".to_owned(),
            ],
            luau_lines: vec![2, 3],
            timeout_secs: 60,
        }
    }

    fn draw(app: &mut App) -> String {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal.draw(|frame| render(app, frame)).expect("draw");
        format!("{}", terminal.backend())
    }

    #[test]
    fn sanitize_replaces_control_and_invisible_characters() {
        assert_eq!(sanitize_for_terminal("a\nb\tc"), "a?b?c");
        assert_eq!(sanitize_for_terminal("plain"), "plain");
        assert_eq!(sanitize_for_terminal("a\u{202e}b"), "a?b");
        assert_eq!(sanitize_for_terminal("a\u{200b}b"), "a?b");
    }

    #[test]
    fn agent_names_are_sanitized_in_the_status_line() {
        let line = agent_line(&AgentSeat::Admitted("evil\u{202e}name".to_owned()));
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(!text.contains('\u{202e}'), "{text:?}");
        assert!(text.contains("evil?name"), "{text:?}");

        let line = agent_line(&AgentSeat::Pending("bad\u{200b}name".to_owned()));
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(!text.contains('\u{200b}'), "{text:?}");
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
        assert_eq!(rule_word(Rule::Allow), ("Allow", Color::Green));
        assert_eq!(rule_word(Rule::Ask), ("Ask", Color::Yellow));
        assert_eq!(rule_word(Rule::Deny), ("Deny", Color::Red));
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
            Some(AppAction::ReconnectStudio)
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
        let text = draw(&mut app);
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
        let text = draw(&mut app);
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

    #[test]
    fn approval_popup_ignores_input_for_its_first_half_second() {
        let mut app = App::new("0.1.0".to_owned());
        app.set_approval(Some((approval_request(1), Duration::from_secs(60))));
        assert!(matches!(app.popup, Some(Popup::Approval(_))));
        assert!(app.approval_ignoring_input(Instant::now()));

        // A stray keypress in the first half second decides nothing and
        // does not close the popup.
        assert_eq!(on_key(&mut app, crossterm::event::KeyCode::Char('a')), None);
        assert!(matches!(app.popup, Some(Popup::Approval(_))));

        // Once the grace period is over the same key approves.
        let opened_at = match &app.popup {
            Some(Popup::Approval(popup)) => popup.opened_at,
            _ => panic!("approval popup"),
        };
        let _ = opened_at;
        if let Some(Popup::Approval(popup)) = &mut app.popup {
            popup.opened_at = Instant::now() - Duration::from_secs(1);
        }
        // Allow needs every line to have been on screen, so draw the
        // popup once first, the way the loop does.
        assert_eq!(on_key(&mut app, crossterm::event::KeyCode::Char('a')), None);
        draw(&mut app);
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Char('a')),
            Some(AppAction::ApproveCall)
        );
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Char('d')),
            Some(AppAction::DenyCall)
        );
    }

    /// A detail view with far more lines than the popup can show.
    fn long_record() -> CallRecord {
        let mut arguments: Vec<DetailLine> =
            vec![DetailLine::plain("{"), DetailLine::plain("  \"code\":")];
        for index in 0..80 {
            arguments.push(DetailLine {
                text: format!("    local v{index} = {index}"),
                luau: true,
            });
        }
        arguments.push(DetailLine::plain("}"));
        CallRecord {
            summary: "execute_luau".to_owned(),
            tool: "execute_luau".to_owned(),
            arguments,
            result: vec!["done".to_owned()],
            is_error: false,
            not_sent: false,
            outcome: "agent to Studio, ok".to_owned(),
        }
    }

    #[test]
    fn approval_popup_shows_luau_as_highlighted_lines() {
        let mut app = App::new("0.1.0".to_owned());
        app.set_approval(Some((approval_request(1), Duration::from_secs(60))));
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(&mut app, frame))
            .expect("draw");
        // The script is real lines, not one JSON string with \n in it,
        // and the keyword and string are colored on screen.
        let buffer = terminal.backend().buffer().clone();
        let mut plain = String::new();
        let mut colored = 0usize;
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                let cell = &buffer[(x, y)];
                plain.push_str(cell.symbol());
                if cell.style().fg == Some(Color::Magenta) || cell.style().fg == Some(Color::Green)
                {
                    colored += 1;
                }
            }
            plain.push('\n');
        }
        assert!(
            plain.contains("local part = Instance.new(\"Part\")"),
            "{plain}"
        );
        assert!(plain.contains("print('hi')"), "{plain}");
        assert!(!plain.contains("\\n"), "{plain}");
        assert!(colored > 10, "expected highlighted cells, got {colored}");
    }

    #[test]
    fn detail_view_scrolls_by_wrapped_row_and_keeps_the_end_reachable() {
        let mut app = App::new("0.1.0".to_owned());
        app.push_call(long_record());
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Enter),
            Some(AppAction::OpenLogEntry(0))
        );
        let first = draw(&mut app);
        assert!(first.contains("more below"), "{first}");
        assert!(first.contains("local v0 = 0"), "{first}");
        // PageDown moves a whole screen of wrapped rows, not ten logical
        // lines, and says when it is at the end.
        let mut screens = 0;
        let mut text = first;
        while text.contains("more below") && screens < 40 {
            on_key(&mut app, crossterm::event::KeyCode::PageDown);
            text = draw(&mut app);
            screens += 1;
        }
        assert!(screens > 1, "expected more than one screen, got {screens}");
        let end = draw(&mut app);
        assert!(end.contains("done"), "last line not reachable: {end}");
        assert!(!end.contains("more below"), "{end}");

        // One step up and the marker is back, so the scroll really moved
        // a single row rather than a page.
        on_key(&mut app, crossterm::event::KeyCode::Up);
        let one_up = draw(&mut app);
        assert!(one_up.contains("more below"), "{one_up}");
        // A wrapped line is reachable: a very long single argument line
        // shows its tail after scrolling down.
        let mut long = CallRecord::refused("summary", "echo", "reason", "denied");
        long.result = vec![format!("start {}", "w".repeat(600) + " tailend")];
        let mut app = App::new("0.1.0".to_owned());
        app.push_call(long);
        on_key(&mut app, crossterm::event::KeyCode::Enter);
        let _ = draw(&mut app);
        let mut seen_tail = false;
        for _ in 0..30 {
            on_key(&mut app, crossterm::event::KeyCode::PageDown);
            if draw(&mut app).contains("tailend") {
                seen_tail = true;
                break;
            }
        }
        assert!(
            seen_tail,
            "wrapped text past the popup height was unreachable"
        );
    }

    #[test]
    fn the_mouse_wheel_scrolls_a_detail_view() {
        let mut app = App::new("0.1.0".to_owned());
        app.push_call(long_record());
        on_key(&mut app, crossterm::event::KeyCode::Enter);
        let _ = draw(&mut app);
        let before = match &app.popup {
            Some(Popup::LogDetail(view)) => view.scroll,
            _ => panic!("detail popup"),
        };
        let wheel = |app: &mut App, kind: crossterm::event::MouseEventKind| {
            on_mouse(
                app,
                crossterm::event::MouseEvent {
                    kind,
                    column: 10,
                    row: 10,
                    modifiers: crossterm::event::KeyModifiers::NONE,
                },
            )
        };
        wheel(&mut app, crossterm::event::MouseEventKind::ScrollDown);
        wheel(&mut app, crossterm::event::MouseEventKind::ScrollDown);
        let after = match &app.popup {
            Some(Popup::LogDetail(view)) => view.scroll,
            _ => panic!("detail popup"),
        };
        assert_eq!(after, before + 2);
        wheel(&mut app, crossterm::event::MouseEventKind::ScrollUp);
        let back = match &app.popup {
            Some(Popup::LogDetail(view)) => view.scroll,
            _ => panic!("detail popup"),
        };
        assert_eq!(back, before + 1);
    }

    #[test]
    fn allow_is_disabled_until_the_end_of_a_long_request_has_been_on_screen() {
        let mut app = App::new("0.1.0".to_owned());
        let mut request = approval_request(1);
        request.arguments = vec!["{".to_owned(), "  \"code\":".to_owned()]
            .into_iter()
            .chain((0..80).map(|i| format!("    local v{i} = {i}")))
            .chain(["}".to_owned()])
            .collect();
        request.luau_lines = (2..82).collect();
        app.set_approval(Some((request, Duration::from_secs(60))));
        // Past the input grace, but the popup is drawn and the end is
        // still below the fold.
        if let Some(Popup::Approval(popup)) = &mut app.popup {
            popup.opened_at = Instant::now() - Duration::from_secs(1);
        }
        let first = draw(&mut app);
        assert!(first.contains("scroll to the end"), "{first}");
        assert_eq!(on_key(&mut app, crossterm::event::KeyCode::Char('a')), None);
        // Deny is always there.
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Char('d')),
            Some(AppAction::DenyCall)
        );

        // Scroll to the end: the footer changes and Allow works.
        for _ in 0..40 {
            on_key(&mut app, crossterm::event::KeyCode::PageDown);
            let text = draw(&mut app);
            if !text.contains("scroll to the end") {
                break;
            }
        }
        let last = draw(&mut app);
        assert!(last.contains("A allow"), "{last}");
        assert!(!last.contains("scroll to the end"), "{last}");
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Char('a')),
            Some(AppAction::ApproveCall)
        );

        // A countdown tick does not send the reader to the top or lock
        // Allow again.
        let scroll_before = match &app.popup {
            Some(Popup::Approval(popup)) => popup.view.scroll,
            _ => panic!("approval popup"),
        };
        app.set_approval(Some((approval_request(1), Duration::from_secs(59))));
        let _ = draw(&mut app);
        let scroll_after = match &app.popup {
            Some(Popup::Approval(popup)) => popup.view.scroll,
            _ => panic!("approval popup"),
        };
        assert_eq!(scroll_after, scroll_before);
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Char('a')),
            Some(AppAction::ApproveCall)
        );
    }

    #[test]
    fn permissions_list_scrolls_to_tools_past_the_window() {
        let mut app = App::new("0.1.0".to_owned());
        app.tab = Tab::Permissions;
        app.permission_rows = (0..40)
            .map(|index| PermissionRow {
                tool: format!("tool-{index:02}"),
                rule: Rule::Ask,
            })
            .collect();
        let first = draw(&mut app);
        assert!(first.contains("tool-00"), "{first}");
        assert!(first.contains("of 40"), "{first}");
        assert!(!first.contains("tool-39"), "{first}");

        // The keyboard reaches every row, and the list follows.
        for _ in 0..39 {
            on_key(&mut app, crossterm::event::KeyCode::Down);
        }
        assert_eq!(app.permission_selected, 39);
        let end = draw(&mut app);
        assert!(end.contains("tool-39"), "{end}");
        assert!(!end.contains("tool-00"), "{end}");
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Right),
            Some(AppAction::CycleRule("tool-39".to_owned()))
        );

        // A click on a visible row picks the tool that row shows, and
        // the wheel scrolls the list without moving the selection.
        let _ = draw(&mut app);
        let rows_area = app.permission_rows_area;
        let click_row = rows_area.y + 1 + 1;
        let _ = on_mouse(
            &mut app,
            crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: rows_area.x + 2,
                row: click_row,
                modifiers: crossterm::event::KeyModifiers::NONE,
            },
        );
        let expected = app.permission_window_start + 1;
        assert_eq!(app.permission_selected, expected);

        let start = app.permission_window_start;
        let _ = on_mouse(
            &mut app,
            crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::ScrollUp,
                column: rows_area.x + 2,
                row: rows_area.y + 2,
                modifiers: crossterm::event::KeyModifiers::NONE,
            },
        );
        assert_eq!(app.permission_window_start, start - 1);
        assert_eq!(app.permission_selected, expected);
    }

    #[test]
    fn approval_popup_shows_arguments_and_a_countdown() {
        let mut app = App::new("0.1.0".to_owned());
        app.set_approval(Some((approval_request(1), Duration::from_secs(60))));
        let text = draw(&mut app);
        assert!(text.contains("execute_luau asks for permission"), "{text}");
        assert!(text.contains("60s"), "{text}");
        assert!(text.contains("print('hi')"), "{text}");
        assert!(text.contains("Allow (A)"), "{text}");
        assert!(text.contains("Deny (D)"), "{text}");

        // The countdown ticks without replacing the popup, and the
        // request te id stays the same.
        app.set_approval(Some((approval_request(1), Duration::from_secs(59))));
        let text = draw(&mut app);
        assert!(text.contains("59s"), "{text}");
        let id = match &app.popup {
            Some(Popup::Approval(popup)) => popup.request.id,
            _ => panic!("approval popup"),
        };
        assert_eq!(id, 1);
    }

    #[test]
    fn approval_popup_closes_when_the_wait_ends() {
        let mut app = App::new("0.1.0".to_owned());
        app.set_approval(Some((approval_request(1), Duration::from_secs(60))));
        app.set_approval(None);
        assert_eq!(app.popup, None);
    }

    #[test]
    fn approval_timeout_is_capped_at_sixty_seconds() {
        let mut app = App::new("0.1.0".to_owned());
        app.set_approval(Some((approval_request(1), ASK_TIMEOUT_CAP)));
        let text = draw(&mut app);
        assert!(text.contains("Denies itself in 60s"), "{text}");
    }

    #[test]
    fn permissions_tab_cycles_a_rule_with_the_keyboard() {
        let mut app = App::new("0.1.0".to_owned());
        app.tab = Tab::Permissions;
        app.permission_rows = vec![
            PermissionRow {
                tool: "echo".to_owned(),
                rule: Rule::Ask,
            },
            PermissionRow {
                tool: "execute_luau".to_owned(),
                rule: Rule::Deny,
            },
        ];
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Right),
            Some(AppAction::CycleRule("echo".to_owned()))
        );
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Char(' ')),
            Some(AppAction::CycleRule("echo".to_owned()))
        );
        assert_eq!(on_key(&mut app, crossterm::event::KeyCode::Down), None);
        assert_eq!(app.permission_selected, 1);
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Left),
            Some(AppAction::CycleRule("execute_luau".to_owned()))
        );
        // Set All walks the three rules from whatever the first row is.
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Char('s')),
            Some(AppAction::SetAllRules(Rule::Deny))
        );
        let text = draw(&mut app);
        assert!(text.contains("Ask"), "{text}");
        assert!(text.contains("Deny"), "{text}");
        assert!(text.contains("echo"), "{text}");
        assert!(text.contains("execute_luau"), "{text}");
        assert!(text.contains("Set all known tools to Deny (S)"), "{text}");
    }

    #[test]
    fn permissions_tab_shows_the_rules_file_note() {
        let mut app = App::new("0.1.0".to_owned());
        app.tab = Tab::Permissions;
        let path =
            std::env::temp_dir().join(format!("studioleash-app-rules-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut store = RuleStore::load(path.clone());
        store.register_tool("echo");
        app.set_rules(&store);
        let text = draw(&mut app);
        assert!(text.contains("echo"), "{text}");
        assert!(text.contains("Ask"), "{text}");
        // Registering a tool saved a file, so the tab shows the normal
        // hint rather than a missing file note.
        assert!(!text.contains("Every tool asks"), "{text}");
        assert!(text.contains("Rules are saved as you set them"), "{text}");

        // A corrupt store shows the note and still says Ask for the
        // tools it knows about.
        let corrupt = RuleStore::from_text(path, "{\"rules\": {\"echo\": 3}}");
        app.set_rules(&corrupt);
        assert_eq!(corrupt.effective("echo"), Rule::Ask);
        assert!(corrupt.tools().is_empty());
        app.permission_rows = vec![PermissionRow {
            tool: "echo".to_owned(),
            rule: corrupt.effective("echo"),
        }];
        let text = draw(&mut app);
        assert!(text.contains("Every tool asks"), "{text}");
        assert!(text.contains("echo Ask"), "{text}");
        assert!(!text.contains("Allow"), "{text}");
    }

    #[test]
    fn selecting_a_log_entry_opens_the_detail_view() {
        let mut app = App::new("0.1.0".to_owned());
        app.push_log("StudioLeash started.".to_owned());
        app.push_call(CallRecord {
            summary: "execute_luau".to_owned(),
            tool: "execute_luau".to_owned(),
            arguments: vec![
                DetailLine::plain("{"),
                DetailLine::plain("  \"code\": \"print(1)\""),
                DetailLine::plain("}"),
            ],
            result: vec!["1".to_owned()],
            is_error: false,
            not_sent: false,
            outcome: "agent to Studio, ok".to_owned(),
        });
        // The selection follows the newest line.
        assert_eq!(app.selected_log_index(), Some(1));
        // The plain line has no detail behind it.
        assert_eq!(on_key(&mut app, crossterm::event::KeyCode::Up), None);
        assert_eq!(app.selected_log_index(), Some(0));
        assert_eq!(on_key(&mut app, crossterm::event::KeyCode::Enter), None);
        assert!(app.popup.is_none());

        // The call line opens the detail view with arguments and result.
        app.scroll_log(1);
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Enter),
            Some(AppAction::OpenLogEntry(0))
        );
        let text = draw(&mut app);
        assert!(text.contains("Tool: execute_luau"), "{text}");
        assert!(text.contains("print(1)"), "{text}");
        assert!(text.contains("Result:"), "{text}");
        assert!(text.contains("C copy"), "{text}");
        assert!(text.contains("Esc back"), "{text}");

        // Copy from the detail view, and Back closes it.
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Char('c')),
            Some(AppAction::CopyDetail)
        );
        assert_eq!(
            on_key(&mut app, crossterm::event::KeyCode::Esc),
            Some(AppAction::BackFromDetail)
        );
        assert!(app.popup.is_none());
    }

    #[test]
    fn a_cancelled_approval_nothing_is_left_to_approve() {
        // Kick cancels by emptying the queue; the popup closes and a
        // late decision has nothing to answer.
        let queue = ApprovalQueue::new();
        let described = crate::approval::describe_request(
            &{
                let mut params = rmcp::model::CallToolRequestParams::new("execute_luau");
                params.arguments = Some(serde_json::Map::new());
                params
            },
            Duration::from_secs(60),
        );
        let crate::approval::AskOutcome::Pending { mut receiver, .. } =
            queue.begin(described, Duration::from_secs(60))
        else {
            panic!("pending");
        };
        assert!(queue.cancel().is_some());
        assert_eq!(
            receiver.try_recv().expect("outcome"),
            ApprovalOutcome::Cancelled
        );
        assert!(queue.decide(ApprovalDecision::Allow).is_none());
    }
}

#[cfg(test)]
mod settings_and_update_tests {
    use super::*;
    use crossterm::event::KeyCode;

    #[test]
    fn first_launch_answers_with_y_or_n() {
        let mut app = App::new("0.1.0".to_owned());
        app.popup = Some(Popup::FirstLaunch);
        assert_eq!(
            on_key(&mut app, KeyCode::Char('y')),
            Some(AppAction::FirstLaunchAnswer(true))
        );
        assert!(app.popup.is_none());
        app.popup = Some(Popup::FirstLaunch);
        assert_eq!(
            on_key(&mut app, KeyCode::Esc),
            Some(AppAction::FirstLaunchAnswer(false))
        );
    }

    #[test]
    fn first_launch_ignores_other_keys() {
        let mut app = App::new("0.1.0".to_owned());
        app.popup = Some(Popup::FirstLaunch);
        assert_eq!(on_key(&mut app, KeyCode::Char('x')), None);
        assert!(matches!(app.popup, Some(Popup::FirstLaunch)));
    }

    #[test]
    fn settings_rows_move_and_activate_from_the_keyboard() {
        let mut app = App::new("0.1.0".to_owned());
        app.tab = Tab::Settings;
        assert_eq!(on_key(&mut app, KeyCode::Down), None);
        assert_eq!(app.settings_selected, 1);
        assert_eq!(
            on_key(&mut app, KeyCode::Enter),
            Some(AppAction::SettingActivate(SettingRow::AskTimeout))
        );
        for _ in 0..10 {
            on_key(&mut app, KeyCode::Down);
        }
        assert_eq!(app.settings_selected, SETTING_ROWS.len() - 1);
        assert_eq!(
            on_key(&mut app, KeyCode::Char(' ')),
            Some(AppAction::SettingActivate(SettingRow::CheckForUpdates))
        );
    }

    #[test]
    fn update_popup_install_and_later() {
        let mut app = App::new("0.1.0".to_owned());
        app.popup = Some(Popup::UpdateAvailable {
            version: "0.2.0".to_owned(),
        });
        assert_eq!(
            on_key(&mut app, KeyCode::Char('i')),
            Some(AppAction::InstallUpdate)
        );
        app.popup = Some(Popup::ConfirmInstall {
            version: "0.2.0".to_owned(),
        });
        assert_eq!(
            on_key(&mut app, KeyCode::Char('n')),
            Some(AppAction::DismissPopup)
        );
        assert!(app.popup.is_none());
    }

    #[test]
    fn saved_lines_are_queued_only_while_saving_is_on() {
        let mut app = App::new("0.1.0".to_owned());
        app.push_log("off line".to_owned());
        assert!(app.take_saved_lines().is_empty());
        let on = Settings {
            save_logs_to_file: true,
            ..Settings::default()
        };
        app.set_settings(&on, None);
        app.push_log("on line".to_owned());
        assert_eq!(app.take_saved_lines(), vec!["on line".to_owned()]);
        let off = Settings::default();
        app.set_settings(&off, None);
        app.push_log("later".to_owned());
        assert!(app.take_saved_lines().is_empty());
    }

    #[test]
    fn only_an_admitted_agent_counts_as_a_live_session() {
        let mut app = App::new("0.1.0".to_owned());
        assert!(!app.live_session());
        app.agent = AgentSeat::Pending("x".to_owned());
        assert!(!app.live_session());
        app.agent = AgentSeat::Admitted("x".to_owned());
        assert!(app.live_session());
    }
}
