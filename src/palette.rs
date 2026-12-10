//! Command Palette (`Ctrl+K`) for instant navigation, playback controls, sleep timer, and EQ presets.

use eframe::egui::{self, Align, Color32, Key, Layout, pos2, vec2};

use crate::i18n::{tf, tr};
use crate::theme::c;
use crate::ui;
use crate::{Act, App, View};

#[derive(Default)]
pub struct State {
    pub open: bool,
    pub query: String,
    pub cursor: usize,
    focus_next: bool,
}

impl State {
    pub fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.query.clear();
            self.cursor = 0;
            self.focus_next = true;
        }
    }
}

enum Cmd {
    PlayPause,
    Next,
    Prev,
    Shuffle,
    Repeat,
    Mini,
    OpenEq,
    OpenShortcuts,
    Sleep(Option<u32>),
    View(View),
    History,
    Liked,
    OpenList(String, String, bool),
    ApplyEqPreset(String, f32, [f32; 10]),
}

struct Entry {
    label: String,
    hint: String,
    cmd: Cmd,
}

impl App {
    pub(crate) fn palette_modal(&mut self, ctx: &egui::Context) {
        if !self.palette.open {
            return;
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.palette.open = false;
            return;
        }

        let mut entries = self.palette_entries();
        let q = self.palette.query.trim().to_lowercase();
        if !q.is_empty() {
            entries.retain(|e| {
                let hay = format!("{} {}", e.label, e.hint).to_lowercase();
                q.split_whitespace().all(|w| hay.contains(w))
            });
        }
        entries.truncate(14);
        if self.palette.cursor >= entries.len() && !entries.is_empty() {
            self.palette.cursor = entries.len() - 1;
        }

        let mut run: Option<Cmd> = None;
        if ctx.input(|i| i.key_pressed(Key::ArrowDown)) && !entries.is_empty() {
            self.palette.cursor = (self.palette.cursor + 1) % entries.len();
        }
        if ctx.input(|i| i.key_pressed(Key::ArrowUp)) && !entries.is_empty() {
            self.palette.cursor = self.palette.cursor.checked_sub(1).unwrap_or(entries.len() - 1);
        }
        if ctx.input(|i| i.key_pressed(Key::Enter))
            && let Some(idx) = (!entries.is_empty()).then_some(self.palette.cursor)
        {
            run = Some(entries.swap_remove(idx).cmd);
        }

        let p = c();
        let screen = ctx.available_rect();
        egui::Area::new(egui::Id::new("cmd-palette-scrim"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let r = ui.allocate_response(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha(150));
                if r.clicked() {
                    self.palette.open = false;
                }
            });

        egui::Window::new("palette")
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .fixed_pos(pos2(screen.center().x - 260.0, screen.top() + 88.0))
            .fixed_size(vec2(520.0, 0.0))
            .frame(
                egui::Frame::window(ctx.style().as_ref())
                    .fill(p.bar)
                    .stroke(egui::Stroke::new(1.0, p.line))
                    .corner_radius(12.0)
                    .inner_margin(12.0),
            )
            .show(ctx, |ui| {
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.palette.query)
                        .desired_width(f32::INFINITY)
                        .hint_text(tr("Digite um comando, playlist, ajuste…"))
                        .font(ui::regular(15.0)),
                );
                if self.palette.focus_next {
                    resp.request_focus();
                    self.palette.focus_next = false;
                }
                if resp.changed() {
                    self.palette.cursor = 0;
                }
                ui.add_space(8.0);
                if entries.is_empty() {
                    ui.label(egui::RichText::new(tr("Nenhum comando encontrado.")).font(ui::regular(13.0)).color(p.text2));
                } else {
                    for (i, e) in entries.into_iter().enumerate() {
                        let sel = i == self.palette.cursor;
                        let (r, er) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), egui::Sense::click());
                        if sel || er.hovered() {
                            ui.painter().rect_filled(r, 6.0, if sel { p.selected } else { p.hover });
                        }
                        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r.shrink2(vec2(10.0, 0.0))).layout(Layout::left_to_right(Align::Center)));
                        child.label(egui::RichText::new(&e.label).font(ui::medium(13.5)).color(p.text));
                        child.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(egui::RichText::new(&e.hint).font(ui::regular(12.0)).color(p.text2));
                        });
                        if er.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            run = Some(e.cmd);
                        }
                    }
                }
            });

        if let Some(cmd) = run {
            self.palette.open = false;
            match cmd {
                Cmd::PlayPause => drop(self.mpv.command("cycle", &["pause"])),
                Cmd::Next => drop(self.mpv.command("playlist-next", &[])),
                Cmd::Prev => drop(self.mpv.command("playlist-prev", &[])),
                Cmd::Shuffle => self.acts.push(Act::Shuffle),
                Cmd::Repeat => self.acts.push(Act::Repeat),
                Cmd::Mini => self.acts.push(Act::Mini(!self.mini)),
                Cmd::OpenEq => {
                    self.settings_tab = 0;
                    self.go(View::Settings);
                }
                Cmd::OpenShortcuts => self.show_shortcuts = !self.show_shortcuts,
                Cmd::Sleep(mins) => self.acts.push(Act::SleepTimer(mins)),
                Cmd::View(v) => self.go(v),
                Cmd::History => {
                    self.queue_tab = 1;
                    self.go(View::Queue);
                }
                Cmd::Liked => self.acts.push(Act::Liked),
                Cmd::OpenList(id, title, is_album) => self.open_list(id, title, is_album),
                Cmd::ApplyEqPreset(name, pre, bands) => {
                    self.s.eq_on = true;
                    self.s.eq_preamp_db = pre;
                    self.s.eq_bands_db = bands;
                    self.eq_preset_name = name.clone();
                    self.s.save();
                    self.settings_changed();
                    self.status = tf!("Equalizador: {}", name);
                }
            }
        }
    }

    fn palette_entries(&self) -> Vec<Entry> {
        let mut out = vec![
            Entry { label: tr("Tocar / pausar").into(), hint: tr("Reprodução").into(), cmd: Cmd::PlayPause },
            Entry { label: tr("Próxima faixa").into(), hint: tr("Reprodução").into(), cmd: Cmd::Next },
            Entry { label: tr("Faixa anterior").into(), hint: tr("Reprodução").into(), cmd: Cmd::Prev },
            Entry { label: tr("Aleatório").into(), hint: tr("Reprodução").into(), cmd: Cmd::Shuffle },
            Entry { label: tr("Repetir").into(), hint: tr("Reprodução").into(), cmd: Cmd::Repeat },
            Entry { label: tr("Modo compacto").into(), hint: tr("Janela").into(), cmd: Cmd::Mini },
            Entry { label: tr("Início").into(), hint: tr("Navegação").into(), cmd: Cmd::View(View::Home) },
            Entry { label: tr("Músicas curtidas").into(), hint: tr("Navegação").into(), cmd: Cmd::Liked },
            Entry { label: tr("Fila").into(), hint: tr("Navegação").into(), cmd: Cmd::View(View::Queue) },
            Entry { label: tr("Histórico").into(), hint: tr("Navegação").into(), cmd: Cmd::History },
            Entry { label: tr("Letra").into(), hint: tr("Navegação").into(), cmd: Cmd::View(View::Lyrics) },
            Entry { label: tr("Vídeo").into(), hint: tr("Navegação").into(), cmd: Cmd::View(View::Video) },
            Entry { label: tr("Configurações").into(), hint: tr("Navegação").into(), cmd: Cmd::View(View::Settings) },
            Entry { label: tr("Equalizador").into(), hint: tr("Áudio").into(), cmd: Cmd::OpenEq },
            Entry { label: tr("Atalhos").into(), hint: tr("Ajuda").into(), cmd: Cmd::OpenShortcuts },
            Entry { label: tr("Sleep timer: 15 min").into(), hint: tr("Timer").into(), cmd: Cmd::Sleep(Some(15)) },
            Entry { label: tr("Sleep timer: 30 min").into(), hint: tr("Timer").into(), cmd: Cmd::Sleep(Some(30)) },
            Entry { label: tr("Sleep timer: 60 min").into(), hint: tr("Timer").into(), cmd: Cmd::Sleep(Some(60)) },
            Entry { label: tr("Sleep timer: Desligar").into(), hint: tr("Timer").into(), cmd: Cmd::Sleep(None) },
        ];
        for p in &self.s.custom_eq_presets {
            out.push(Entry {
                label: tf!("EQ: {}", p.name),
                hint: tr("Preset").into(),
                cmd: Cmd::ApplyEqPreset(p.name.clone(), p.preamp_db, p.bands_db),
            });
        }
        for pl in &self.lib.0 {
            out.push(Entry {
                label: pl.name.clone(),
                hint: tr("Playlist").into(),
                cmd: Cmd::OpenList(pl.id.clone(), pl.name.clone(), false),
            });
        }
        for al in &self.lib.1 {
            out.push(Entry {
                label: al.name.clone(),
                hint: tr("Álbum").into(),
                cmd: Cmd::OpenList(al.id.clone(), al.name.clone(), true),
            });
        }
        out
    }
}
