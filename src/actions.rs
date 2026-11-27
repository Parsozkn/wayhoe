//! Shell actions (menu items, Dock clicks, shortcuts).
use crate::{
    shell::{
        apps::spawn,
        notifications::{Closed, Notification},
        Action,
    },
    state::{app_id, win_data},
    Wayhoe,
};
use smithay::utils::SERIAL_COUNTER;

impl Wayhoe {
    pub fn do_action(&mut self, a: Action) {
        self.wake();
        tracing::debug!("action {a:?}");
        match a {
            Action::Launch(id) => match self.ui.res.apps.get(&id).cloned() {
                Some(app) => {
                    app.launch();
                    self.ui.dock.bounce(&id);
                }
                None if id == "wayhoe-settings" => {
                    spawn(&crate::shell::apps::own_binary("wayhoe-settings"));
                    self.ui.dock.bounce(&id);
                }
                None => spawn(&id),
            },
            Action::Spawn(cmd) => spawn(&cmd),
            Action::ActivateApp(id) => {
                let wins = self.windows_of_app(&id);
                if wins.is_empty() {
                    self.do_action(Action::Launch(id));
                    return;
                }
                // macOS: clicking an app on another desktop switches there
                if !wins
                    .iter()
                    .any(|w| self.space.element_location(w).is_some())
                {
                    if let Some(ws) = wins
                        .iter()
                        .find_map(|w| self.workspace_of(w))
                        .filter(|&ws| ws != self.ws_current)
                    {
                        self.switch_workspace(ws);
                    }
                }
                let wins = self.windows_of_app(&id);
                for w in &wins {
                    self.unminimize(w);
                }
                // bring every window of the app forward, the most recent on top
                for w in wins.iter().rev() {
                    self.space.raise_element(w, false);
                }
                self.focus_window(wins.first().cloned(), SERIAL_COUNTER.next_serial());
            }
            Action::CloseFocused => {
                if let Some(w) = self.focused_window() {
                    self.close(&w);
                }
            }
            Action::AppMenu(id) => {
                if let Some((addr, _)) = self.focused_app_menu() {
                    crate::appmenu::activate(addr, id);
                }
            }
            Action::QuitFocusedApp => {
                if let Some(w) = self.focused_window() {
                    let id = app_id(&w);
                    let wins = self.windows_of_app(&id);
                    for w in if wins.is_empty() { vec![w] } else { wins } {
                        self.close(&w);
                    }
                }
            }
            Action::QuitApp(id) => {
                for w in self.windows_of_app(&id) {
                    self.close(&w);
                }
            }
            Action::HideFocusedApp => {
                if let Some(w) = self.focused_window() {
                    for w in self.windows_of_app(&app_id(&w)) {
                        if self.space.element_location(&w).is_some() {
                            self.minimize(&w);
                        }
                    }
                }
            }
            Action::HideOthers => {
                let keep = self.focused_window().map(|w| app_id(&w));
                let others: Vec<_> = self
                    .space
                    .elements()
                    .filter(|w| Some(app_id(w)) != keep)
                    .cloned()
                    .collect();
                for w in others {
                    self.minimize(&w);
                }
            }
            Action::MinimizeFocused => {
                if let Some(w) = self.focused_window() {
                    self.minimize(&w);
                }
            }
            Action::ZoomFocused => {
                if let Some(w) = self.focused_window() {
                    self.toggle_zoom(&w);
                }
            }
            Action::FullscreenFocused => {
                if let Some(w) = self.focused_window() {
                    self.toggle_fullscreen(&w);
                }
            }
            Action::RaiseAll => {
                if let Some(w) = self.focused_window() {
                    for o in self.windows_of_app(&app_id(&w)).iter().rev() {
                        self.space.raise_element(o, false);
                    }
                    self.space.raise_element(&w, true);
                }
            }
            Action::SendKeys(codes) => self.send_keys(&codes),
            Action::Lock => self.lock(),
            Action::MissionControl => self.toggle_mission(),
            Action::Apps => self.ui.toggle_launchpad(),
            Action::Zoom(d) => {
                self.zoom = match d {
                    0 => 1.0,
                    d => (self.zoom + d as f64 * 0.5).clamp(1.0, 8.0),
                };
            }
            Action::InvertColors => self.invert = !self.invert,
            Action::ToggleStageManager => self.toggle_stage_manager(),
            Action::CycleAppWindows(back) => {
                // macOS Cmd+`: the focused app's next window comes forward
                let Some(f) = self.focused_window() else { return };
                let id = crate::state::app_id(&f);
                let mut wins: Vec<smithay::desktop::Window> = self.space.elements().filter(|w| crate::state::app_id(w) == id).cloned().collect();
                if wins.len() < 2 {
                    return;
                }
                // stacking order is bottom first: the bottom one comes up, or back: the top goes down
                // forward: the bottom-most comes up (cycles through all); back: the one under the top
                let next = if back { wins[wins.len() - 2].clone() } else { wins.remove(0) };
                self.space.raise_element(&next, true);
                self.focus_window(Some(next), smithay::utils::SERIAL_COUNTER.next_serial());
            }
            Action::ShowDesktop => {
                if self.desktop_shown.is_empty() {
                    let all: Vec<smithay::desktop::Window> = self.space.elements().cloned().collect();
                    for w in &all {
                        self.minimize(w);
                    }
                    self.desktop_shown = all;
                } else {
                    for w in std::mem::take(&mut self.desktop_shown) {
                        self.unminimize(&w);
                    }
                    self.focus_top();
                }
            }
            Action::OpenFiles => {
                let files = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("wayhoe-files"))).filter(|p| p.exists());
                let cmd = files.map(|p| p.display().to_string()).unwrap_or_else(|| "xdg-open ~".into());
                crate::shell::apps::spawn(&cmd);
            }
            Action::AppExpose => self.app_expose(),
            Action::ToggleRecording => self.toggle_recording(),
            Action::Arrange(n) => self.arrange(n),
            Action::EditWidgets => {
                let g = self.output_geo();
                self.ui.gallery = Some(crate::shell::widgets::Gallery::new((g.size.w, g.size.h)));
            }
            Action::SetWidgets(v) => {
                self.config.widgets = v.clone();
                crate::config::save_key("widgets", toml::Value::Array(v.into_iter().map(toml::Value::String).collect()));
            }
            Action::NextLayout => {
                let kb = self.seat.get_keyboard().unwrap();
                kb.with_xkb_state(self, |mut ctx| ctx.cycle_next_layout());
            }
            Action::AskClaude(q) => {
                let Some(s) = &mut self.ui.spotlight else { return };
                match (crate::claude::api_key(&self.config), self.claude_tx.clone()) {
                    (Some(key), Some(tx)) => {
                        s.answer = Some(String::new());
                        std::thread::spawn(move || {
                            let _ = tx.send(crate::claude::ask(&key, &q));
                        });
                    }
                    _ => s.answer = Some("Set ANTHROPIC_API_KEY or claude_api_key in ~/.config/wayhoe/config.toml to ask Claude.".into()),
                }
            }
            Action::ClipboardHistory => {
                self.ui.clip_picker = if self.ui.clip_picker.is_some() {
                    None
                } else {
                    Some(crate::shell::clipboard::Picker::new())
                };
            }
            Action::PasteHistory(i) => {
                self.ui.clip_picker = None;
                if let Some(text) = self.ui.clip_history.get(i).cloned() {
                    let dh = self.display_handle.clone();
                    let seat = self.seat.clone();
                    let mimes = [
                        "text/plain;charset=utf-8",
                        "text/plain",
                        "UTF8_STRING",
                        "TEXT",
                        "STRING",
                    ]
                    .map(String::from)
                    .to_vec();
                    smithay::wayland::selection::data_device::set_data_device_selection(
                        &dh,
                        &seat,
                        mimes,
                        std::sync::Arc::new(text.into_bytes()),
                    );
                }
            }
            Action::Media(m) => self.ui.poller.media(m),
            Action::Workspace(n) => self.switch_workspace(n),
            Action::WorkspaceRel(d) => {
                let n = self.ws_current as i32 + d;
                if n >= 0 && (n as usize) < self.ws_count() {
                    self.switch_workspace(n as usize);
                }
            }
            Action::MoveToWorkspace(n) => self.move_focused_to_workspace(n),
            Action::AuthCancel => {
                if let Some(mut a) = self.ui.auth.take() {
                    a.finish(false);
                }
            }
            Action::AuthSubmit(pw) => {
                if let (Some(a), Some(tx)) = (&self.ui.auth, self.polkit_tx.clone()) {
                    let (user, cookie) = (a.user.clone(), a.cookie.clone());
                    std::thread::spawn(move || {
                        let ok = crate::polkit::verify(&user, &cookie, &pw);
                        drop(pw);
                        let _ = tx.send(ok);
                    });
                }
            }
            Action::Screenshot { region, clipboard } => self.screenshot(
                region,
                if clipboard {
                    crate::screenshot::Dest::Clipboard
                } else {
                    crate::screenshot::Dest::Desktop
                },
            ),
            Action::OpenPath(p) => {
                let _ = std::process::Command::new("xdg-open").arg(p).spawn();
            }
            Action::Sleep => {
                self.lock();
                spawn("systemctl suspend");
            }
            Action::Volume(d) => self.change_level(crate::shell::osd::Kind::Volume, d),
            Action::Brightness(d) => self.change_level(crate::shell::osd::Kind::Brightness, d),
            Action::SetDark(d) => self.set_dark(d),
            Action::Exit => {
                tracing::info!("exit requested");
                self.loop_signal.stop();
            }
            Action::ShowShortcuts => {
                let body = "⌘ is the Super key. ⌘Space Spotlight · ⌘Tab switch apps · ⌘Q quit · ⌘W close · ⌘M minimize · ⌘H hide · ⌃⌘F full screen · ⌘←/→ tile · ⌘↑ zoom · ⌘Return terminal · ⇧⌘Q log out";
                self.ui.notifs.push(Notification {
                    id: u32::MAX - 1,
                    app_name: "Wayhoe".into(),
                    app_icon: "preferences-desktop".into(),
                    summary: "Wayhoe Shortcuts".into(),
                    body: body.into(),
                    has_default_action: false,
                    expire: Some(std::time::Duration::from_secs(12)),
                    created: std::time::Instant::now(),
                    wall: chrono::Local::now(),
                    actions: vec![],
                });
            }
        }
    }

    /// Re-fit zoomed/fullscreen windows after an output change.
    pub fn on_output_resized(&mut self) {
        if let Some(o) = self.output() {
            smithay::desktop::layer_map_for_output(&o).arrange();
        }
        let wins: Vec<_> = self.space.elements().cloned().collect();
        for w in wins {
            let (zoomed, fs) = {
                let d = win_data(&w);
                (d.zoomed, d.fullscreen)
            };
            if fs {
                let geo = self.output_geo();
                crate::state::configure_size(&w, geo.loc, geo.size);
                self.space.map_element(w.clone(), geo.loc, false);
            } else if zoomed {
                let area = self.usable_area();
                self.set_frame(&w, area);
            }
        }
    }

    /// A banner went away: tell the client over D-Bus.
    pub fn notification_closed(&mut self, c: Closed) {
        let (id, reason, invoked) = match c {
            Closed::Expired(id) => (id, 1u32, None),
            Closed::Dismissed(id) => (id, 2, None),
            Closed::Invoked(id) => (id, 2, Some("default".to_string())),
            Closed::Action(id, key) => (id, 2, Some(key)),
        };
        if let Some(conn) = &self.dbus {
            let path = "/org/freedesktop/Notifications";
            let iface = "org.freedesktop.Notifications";
            if let Some(key) = invoked {
                let _ = conn.emit_signal(
                    None::<&str>,
                    path,
                    iface,
                    "ActionInvoked",
                    &(id, key.as_str()),
                );
            }
            let _ = conn.emit_signal(
                None::<&str>,
                path,
                iface,
                "NotificationClosed",
                &(id, reason),
            );
        }
    }
}
