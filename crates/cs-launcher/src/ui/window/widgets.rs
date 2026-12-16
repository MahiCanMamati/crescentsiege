use std::path::PathBuf;
use std::sync::Arc;

use egui::{
    Align, Button, Color32, ComboBox, Context, DragValue, Frame, Id, Layout, Modal, Panel, ProgressBar,
    RichText, ScrollArea, Stroke, TextEdit, TextStyle, Theme, ThemePreference, Ui, Vec2,
};

use cs_profile::settings_schema::SettingType;
use toml::Value;

use crate::game_settings::{GameSettingRow, Stored};
use crate::realms::TrustDetails;
use crate::settings::{OnPlay, Settings};
use crate::strings;
use crate::ui::model::{Action, ButtonView, Dialog, GameSettingsView, View};

const BACKGROUND: Color32 = Color32::from_rgb(19, 23, 31);
const SURFACE: Color32 = Color32::from_rgb(28, 33, 43);
const RAISED: Color32 = Color32::from_rgb(37, 44, 56);
const BORDER: Color32 = Color32::from_rgb(53, 63, 78);
const TEXT: Color32 = Color32::from_rgb(232, 236, 244);
const MUTED: Color32 = Color32::from_rgb(168, 180, 198);
const ACCENT: Color32 = Color32::from_rgb(235, 189, 114);
const ERROR: Color32 = Color32::from_rgb(255, 168, 156);

/// The launcher's one look, the same on every platform: egui is pinned to its dark theme, so
/// the system's light theme can't switch it to egui's light style, and both theme slots hold
/// the launcher style in case anything reads the light one.
pub(super) fn style(ctx: &Context) {
    ctx.set_theme(ThemePreference::Dark);
    let style = launcher_style(&ctx.style_of(Theme::Dark));
    ctx.set_style_of(Theme::Dark, style.clone());
    ctx.set_style_of(Theme::Light, style);
}

fn launcher_style(base: &egui::Style) -> egui::Style {
    let mut style = base.clone();
    style.spacing.item_spacing = Vec2::new(10.0, 8.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    if let Some(body) = style.text_styles.get_mut(&TextStyle::Body) {
        body.size = 15.0;
    }
    let mut visuals = egui::Visuals::dark();
    visuals.override_text_color = Some(TEXT);
    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = SURFACE;
    visuals.extreme_bg_color = BACKGROUND;
    visuals.hyperlink_color = ACCENT;
    visuals.error_fg_color = ERROR;
    visuals.selection.bg_fill = Color32::from_rgb(77, 64, 51);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.inactive.bg_fill = RAISED;
    visuals.widgets.inactive.weak_bg_fill = RAISED;
    visuals.widgets.hovered.bg_fill = BORDER;
    visuals.widgets.hovered.weak_bg_fill = BORDER;
    style.visuals = visuals;
    style
}

pub(super) fn preserve_edits(view: &mut View, previous: &View) {
    // A progress refresh can arrive while a text field or a settings control is being edited.
    match (&mut view.dialog, &previous.dialog) {
        (
            Some(Dialog::Add { url, path }),
            Some(Dialog::Add {
                url: old_url,
                path: old_path,
            }),
        ) => {
            url.clone_from(old_url);
            path.clone_from(old_path);
        }
        (Some(Dialog::Rename { label }), Some(Dialog::Rename { label: old })) => label.clone_from(old),
        (
            Some(Dialog::Crash {
                contents,
                destination,
                ..
            }),
            Some(Dialog::Crash {
                contents: old_contents,
                destination: old,
                ..
            }),
        ) if Arc::ptr_eq(contents, old_contents) => destination.clone_from(old),
        (
            Some(Dialog::Settings { draft, game, .. }),
            Some(Dialog::Settings {
                draft: old,
                game: old_game,
                ..
            }),
        ) => {
            draft.clone_from(old);
            if let (Some(game), Some(old_game)) = (game, old_game) {
                for row in &mut game.rows {
                    if let Some(old) = old_game.rows.iter().find(|old| old.key == row.key) {
                        row.edit.clone_from(&old.edit);
                    }
                }
            }
        }
        _ => {}
    }
}

pub(super) fn draw(ui: &mut Ui, view: &mut View, pending: bool) -> Option<Action> {
    let t = |id| strings::get(&view.language, id).unwrap_or(id);
    let mut action = None;
    Panel::top("header")
        .frame(Frame::new().fill(SURFACE).inner_margin(16))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(t("launcher.title")).size(22.0).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(t("launcher.settings.title")).clicked() {
                        action = Some(Action::Settings);
                    }
                });
            });
        });

    Panel::left("realm_list")
        .size_range(216.0..=216.0)
        .resizable(false)
        .frame(Frame::new().fill(SURFACE).inner_margin(14))
        .show(ui, |ui| {
            ui.label(RichText::new(t("launcher.realms")).size(18.0).strong());
            if ui
                .add_sized([ui.available_width(), 32.0], Button::new(t("launcher.realm.add")))
                .clicked()
            {
                action = Some(Action::AddRealm);
            }
            let selected_index = view
                .realms
                .iter()
                .position(|row| Some(&row.id) == view.selected.as_ref());
            if let Some(index) = selected_index {
                Panel::bottom("realm_actions").frame(Frame::NONE).show(ui, |ui| {
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(index > 0, Button::new(t("launcher.realm.move_up")))
                            .clicked()
                        {
                            action = Some(Action::MoveUp);
                        }
                        if ui
                            .add_enabled(
                                index + 1 < view.realms.len(),
                                Button::new(t("launcher.realm.move_down")),
                            )
                            .clicked()
                        {
                            action = Some(Action::MoveDown);
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button(t("launcher.realm.rename")).clicked() {
                            action = Some(Action::Rename);
                        }
                        if ui.button(t("launcher.realm.remove_action")).clicked() {
                            action = Some(Action::Remove);
                        }
                    });
                });
            }
            ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                for (index, realm) in view.realms.iter().enumerate() {
                    let selected = selected_index == Some(index);
                    let button = Button::new(&realm.name).selected(selected).truncate();
                    if ui
                        .add_sized([ui.available_width(), 36.0], button)
                        .on_hover_text(&realm.name)
                        .clicked()
                    {
                        action = Some(Action::Select(realm.id.clone()));
                    }
                }
            });
        });

    egui::CentralPanel::default()
        .frame(Frame::new().fill(BACKGROUND).inner_margin(22))
        .show(ui, |ui| {
            if let Some(notice) = &view.launcher_notice {
                ui.label(RichText::new(notice).color(ACCENT));
                if view.launcher_retry && ui.link(t("launcher.retry")).clicked() {
                    action = Some(Action::RetryLauncher);
                }
            }
            if let Some(notice) = &view.notice
                && view.dialog.is_none()
            {
                ui.label(notice);
            }
            let Some(name) = &view.name else {
                ui.label(t("launcher.no_realm"));
                return;
            };
            ui.add(egui::Label::new(RichText::new(name).size(31.0).strong()).truncate())
                .on_hover_text(name);
            if let Some(button) = &view.button {
                Panel::bottom("play_actions").frame(Frame::NONE).show(ui, |ui| {
                    ui.separator();
                    play_bar(ui, button, &t, &mut action);
                });
            }
            if view.news.is_empty() {
                ui.label(RichText::new(t("launcher.news.empty")).color(MUTED));
                return;
            }
            ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                for (index, item) in view.news.iter().enumerate() {
                    Frame::new()
                        .fill(SURFACE)
                        .stroke(Stroke::new(1.0, BORDER))
                        .corner_radius(6)
                        .inner_margin(12)
                        .show(ui, |ui| {
                            ui.take_available_width();
                            ui.label(RichText::new(&item.date).size(12.0).color(MUTED));
                            ui.label(RichText::new(&item.title).size(19.0).strong());
                            if let Some(body) = &item.body {
                                ui.label(body);
                            }
                            if let Some(url) = &item.url
                                && ui.link(t("launcher.news.link")).on_hover_text(url).clicked()
                            {
                                action = Some(Action::OpenNews(index));
                            }
                        });
                }
            });
        });

    if let Some(dialog) = &mut view.dialog {
        let mut dialog_action = None;
        let context = ui.ctx();
        let width = (context.content_rect().width() - 88.0).min(570.0);
        let height = (context.content_rect().height() - 110.0).min(480.0);
        let result = Modal::new(Id::unique("launcher_dialog")).show(context, |ui| {
            ui.set_width(width);
            ui.set_max_width(width);
            ui.add_enabled_ui(!pending, |ui| {
                ScrollArea::vertical()
                    .max_height(height)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        if let Some(notice) = &view.notice {
                            ui.label(RichText::new(notice).color(ERROR));
                        }
                        dialog_action = draw_dialog(ui, dialog, &view.language, &t);
                    });
            });
        });
        if result.should_close() && dialog_action.is_none() {
            dialog_action = Some(Action::Dismiss);
        }
        action = dialog_action;
    }
    if pending { None } else { action }
}

fn play_bar(
    ui: &mut Ui,
    button: &ButtonView,
    t: &impl Fn(&'static str) -> &'static str,
    action: &mut Option<Action>,
) {
    if let Some(error) = &button.error {
        ui.label(RichText::new(error).color(ERROR));
    }
    if let Some(detail) = &button.detail {
        ui.label(RichText::new(detail).color(MUTED));
    }
    if let Some(fraction) = button.fraction {
        ui.add(ProgressBar::new(fraction).fill(ACCENT));
    }
    ui.horizontal(|ui| {
        let primary = if button.state.enabled() {
            Button::new(RichText::new(button.label).color(BACKGROUND).size(19.0).strong()).fill(ACCENT)
        } else {
            Button::new(RichText::new(button.label).size(19.0))
        }
        .min_size(Vec2::new(174.0, 45.0));
        if ui.add_enabled(button.state.enabled(), primary).clicked() {
            *action = Some(Action::PressButton);
        }
        if button.retry && ui.link(t("launcher.retry")).clicked() {
            *action = Some(Action::Retry);
        }
    });
}

fn draw_dialog(
    ui: &mut Ui,
    dialog: &mut Dialog,
    language: &str,
    t: &impl Fn(&'static str) -> &'static str,
) -> Option<Action> {
    match dialog {
        Dialog::Add { url, path } => {
            ui.heading(t("launcher.realm.add"));
            ui.label(t("launcher.realm.url"));
            let link = ui.add(TextEdit::singleline(url).desired_width(f32::INFINITY));
            if (ui.button(t("launcher.realm.add")).clicked() || submitted(ui, &link))
                && !url.trim().is_empty()
            {
                return Some(Action::AddUrl(url.clone()));
            }
            ui.separator();
            ui.label(t("launcher.realm.file"));
            let file = ui.add(TextEdit::singleline(path).desired_width(f32::INFINITY));
            if (ui.button(t("launcher.realm.open_file")).clicked() || submitted(ui, &file))
                && !path.trim().is_empty()
            {
                return Some(Action::AddFile(PathBuf::from(path.trim())));
            }
            close(ui, t("launcher.cancel"))
        }
        Dialog::Rename { label } => {
            ui.heading(t("launcher.realm.rename"));
            ui.label(t("launcher.realm.local_name"));
            let name = ui.add(TextEdit::singleline(label).desired_width(f32::INFINITY));
            if submitted(ui, &name) {
                return Some(Action::SaveName(label.clone()));
            }
            dialog_buttons(ui, t("launcher.save"), Action::SaveName(label.clone()), t)
        }
        Dialog::Trust {
            title,
            previous,
            proposed,
            warnings,
        } => {
            ui.heading(*title);
            for warning in warnings {
                ui.label(RichText::new(*warning).color(ACCENT));
            }
            if let Some(previous) = previous {
                ui.columns(2, |columns| {
                    if let [old, new] = columns {
                        old.label(RichText::new(t("launcher.realm.previous")).strong());
                        trust(old, previous, t);
                        new.label(RichText::new(t("launcher.realm.proposed")).strong());
                        trust(new, proposed, t);
                    }
                });
            } else {
                trust(ui, proposed, t);
            }
            dialog_buttons(ui, t("launcher.accept"), Action::Confirm, t)
        }
        Dialog::Remove { prompt, label } => {
            ui.heading(*prompt);
            ui.label(label.as_str());
            dialog_buttons(ui, t("launcher.realm.remove_action"), Action::Confirm, t)
        }
        Dialog::ResetHistory { prompt } => {
            ui.heading(prompt.as_str());
            dialog_buttons(ui, t("launcher.settings.reset_history"), Action::Confirm, t)
        }
        Dialog::Crash {
            contents,
            can_send,
            error,
            destination,
        } => {
            ui.heading(t("launcher.crash.title"));
            ui.label(t("launcher.crash.preview"));
            ScrollArea::vertical()
                .id_salt("report_contents")
                .max_height(182.0)
                .show(ui, |ui| {
                    ui.add(egui::Label::new(contents.as_ref()).wrap().selectable(true));
                });
            if let Some(error) = error {
                ui.label(RichText::new(error.as_str()).color(ERROR));
            }
            if *can_send && ui.button(t("launcher.crash.send")).clicked() {
                return Some(Action::SendCrash);
            }
            ui.label(t("launcher.crash.path"));
            let path = ui.add(TextEdit::singleline(destination).desired_width(f32::INFINITY));
            let path_entered = !destination.trim().is_empty();
            if (ui
                .add_enabled(path_entered, Button::new(t("launcher.crash.save")))
                .clicked()
                || submitted(ui, &path))
                && path_entered
            {
                return Some(Action::SaveCrash(PathBuf::from(destination.trim())));
            }
            close(ui, t("launcher.close"))
        }
        Dialog::Settings {
            draft,
            version,
            build_host,
            realm_idle,
            game,
        } => {
            ui.heading(t("launcher.settings.title"));
            ui.label(version.as_str());
            if let Some(host) = build_host {
                ui.label(t("launcher.settings.build_host"));
                ui.label(host.as_str());
            } else {
                ui.label(t("launcher.settings.no_build_host"));
            }
            settings(ui, draft, *realm_idle, game.as_mut(), language, t)
        }
    }
}

fn submitted(ui: &Ui, response: &egui::Response) -> bool {
    response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter))
}

fn dialog_buttons(
    ui: &mut Ui,
    label: &str,
    confirm: Action,
    t: &impl Fn(&'static str) -> &'static str,
) -> Option<Action> {
    ui.separator();
    ui.horizontal(|ui| {
        if ui.button(label).clicked() {
            Some(confirm)
        } else {
            close(ui, t("launcher.cancel"))
        }
    })
    .inner
}

fn close(ui: &mut Ui, label: &str) -> Option<Action> {
    ui.button(label).clicked().then_some(Action::Dismiss)
}

fn trust(ui: &mut Ui, details: &TrustDetails, t: &impl Fn(&'static str) -> &'static str) {
    ui.label(RichText::new(&details.name).size(20.0));
    ui.label(RichText::new(t("launcher.realm.content_host")).color(MUTED));
    ui.label(details.content_host.as_str());
    ui.label(RichText::new(t("launcher.realm.content_keys")).color(MUTED));
    for fingerprint in &details.content_fingerprints {
        ui.add(egui::Label::new(fingerprint.as_str()).wrap().selectable(true));
    }
    ui.label(RichText::new(t("launcher.realm.build_host")).color(MUTED));
    ui.label(details.build_host.as_str());
    ui.label(RichText::new(t("launcher.realm.build_keys")).color(MUTED));
    for fingerprint in &details.build_fingerprints {
        ui.add(egui::Label::new(fingerprint.as_str()).wrap().selectable(true));
    }
}

fn settings(
    ui: &mut Ui,
    draft: &mut Settings,
    realm_idle: bool,
    game: Option<&mut GameSettingsView>,
    language: &str,
    t: &impl Fn(&'static str) -> &'static str,
) -> Option<Action> {
    ui.separator();
    egui::Grid::new("launcher_settings")
        .num_columns(2)
        .show(ui, |ui| {
            let language_name = |tag: &str| {
                if tag.is_empty() {
                    t("launcher.settings.language_system").to_owned()
                } else {
                    strings::message(tag, &format!("launcher.settings.language.{tag}"), &[])
                }
            };
            ui.label(t("launcher.settings.language"));
            ComboBox::from_id_salt("language")
                .selected_text(language_name(&draft.language))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut draft.language, String::new(), language_name(""));
                    for tag in strings::tags() {
                        ui.selectable_value(&mut draft.language, tag.to_owned(), language_name(tag));
                    }
                });
            ui.end_row();
            ui.label(t("launcher.settings.bandwidth"));
            ui.add(DragValue::new(&mut draft.bandwidth_kib).range(0..=1_000_000))
                .on_hover_text(t("launcher.settings.unlimited"));
            ui.end_row();
            ui.label(t("launcher.settings.connections"));
            ui.add(DragValue::new(&mut draft.connections).range(1..=16));
            ui.end_row();
            ui.label(t("launcher.settings.on_play"));
            let minimise = t("launcher.settings.minimise");
            let close = t("launcher.settings.close");
            ComboBox::from_id_salt("on_play")
                .selected_text(if draft.on_play == OnPlay::Close {
                    close
                } else {
                    minimise
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut draft.on_play, OnPlay::Minimise, minimise);
                    ui.selectable_value(&mut draft.on_play, OnPlay::Close, close);
                });
            ui.end_row();
            ui.label(t("launcher.settings.tries"));
            ui.add(DragValue::new(&mut draft.download_tries).range(1..=10));
            ui.end_row();
            ui.label(t("launcher.settings.retry_s"));
            ui.add(
                DragValue::new(&mut draft.download_retry_s)
                    .range(0.5..=10.0)
                    .speed(0.1),
            );
            ui.end_row();
        });
    ui.separator();
    let chosen = ui
        .horizontal_wrapped(|ui| {
            if ui
                .add_enabled(realm_idle, Button::new(t("launcher.settings.verify")))
                .clicked()
            {
                Some(Action::VerifyFiles)
            } else if ui
                .add_enabled(realm_idle, Button::new(t("launcher.settings.reset_history")))
                .clicked()
            {
                Some(Action::ResetHistory)
            } else if ui.button(t("launcher.settings.logs")).clicked() {
                Some(Action::OpenLogs)
            } else {
                None
            }
        })
        .inner;
    let game = game.and_then(|game| game_settings(ui, game, language, t));
    let save = dialog_buttons(ui, t("launcher.save"), Action::SaveSettings(draft.clone()), t);
    chosen.or(game).or(save)
}

/// LCH-045's section: each change is written at once, apart from the launcher's own settings,
/// which wait for Save.
fn game_settings(
    ui: &mut Ui,
    game: &mut GameSettingsView,
    language: &str,
    t: &impl Fn(&'static str) -> &'static str,
) -> Option<Action> {
    ui.separator();
    ui.label(
        RichText::new(strings::message(
            language,
            "launcher.game.title",
            &[("realm", &game.realm)],
        ))
        .size(18.0)
        .strong(),
    );
    ui.label(RichText::new(t("launcher.game.saved_at_once")).color(MUTED));
    if game.read_only {
        ui.label(RichText::new(t("launcher.game.read_only")).color(ACCENT));
    }
    if let Some(problem) = &game.problem {
        ui.label(RichText::new(problem).color(ERROR));
    }
    let mut action = None;
    ui.add_enabled_ui(!game.read_only, |ui| {
        egui::Grid::new("game_settings").num_columns(3).show(ui, |ui| {
            for row in &mut game.rows {
                let label = strings::get(language, &format!("launcher.game.{}", row.key))
                    .map_or_else(|| row.key.clone(), str::to_owned);
                ui.label(label).on_hover_text(&row.key);
                if let Some(value) = game_control(ui, row, t) {
                    action = Some(Action::GameSetting {
                        key: row.key.clone(),
                        value: Some(value),
                    });
                }
                ui.horizontal(|ui| {
                    let shown = |value: &Value| shown_value(&row.key, value, t);
                    match &row.stored {
                        Stored::Default => {
                            ui.label(RichText::new(t("launcher.game.default")).color(MUTED))
                                .on_hover_text(t("launcher.game.default_hint"));
                        }
                        Stored::Set(_) => {}
                        Stored::Adjusted { stored, used } => {
                            ui.label(RichText::new("!").color(ACCENT))
                                .on_hover_text(strings::message(
                                    language,
                                    "launcher.game.adjusted",
                                    &[("stored", &shown(stored)), ("used", &shown(used))],
                                ));
                        }
                        Stored::Invalid(stored) => {
                            ui.label(RichText::new("!").color(ERROR))
                                .on_hover_text(strings::message(
                                    language,
                                    "launcher.game.invalid",
                                    &[("stored", &shown(stored))],
                                ));
                        }
                    }
                    if row.stored != Stored::Default && ui.small_button(t("launcher.game.reset")).clicked() {
                        action = Some(Action::GameSetting {
                            key: row.key.clone(),
                            value: None,
                        });
                    }
                });
                ui.end_row();
            }
        });
    });
    action
}

/// How a value reads in the section.
fn shown_value(key: &str, value: &Value, t: &impl Fn(&'static str) -> &'static str) -> String {
    match (key, value) {
        ("video.monitor", Value::String(name)) if name.is_empty() => t("launcher.game.primary").to_owned(),
        ("video.refresh_rate", Value::Integer(0)) => t("launcher.game.highest").to_owned(),
        (_, Value::String(text)) if text == "auto" => t("launcher.game.auto").to_owned(),
        (_, Value::String(text)) => text.clone(),
        (_, Value::Array(sides)) => match sides.as_slice() {
            [width, height] => format!("{width} \u{d7} {height}"),
            _ => value.to_string(),
        },
        _ => value.to_string(),
    }
}

/// The row's control. Returns a value to commit: at once for a choice or a toggle, when a drag
/// ends or the field loses focus for a number or a text.
fn game_control(
    ui: &mut Ui,
    row: &mut GameSettingRow,
    t: &impl Fn(&'static str) -> &'static str,
) -> Option<Value> {
    let current = row.shown().cloned().unwrap_or(Value::Boolean(false));
    let key = row.key.clone();
    let enumerated = match &row.ty {
        SettingType::Enum(values) => Some(values.iter().map(|value| Value::String(value.clone())).collect()),
        SettingType::Float {
            min,
            max,
            step,
            auto: true,
        } => {
            let steps = ((max - min) / step).round() as u32;
            Some(
                std::iter::once(Value::String("auto".into()))
                    .chain((0..=steps).map(|n| Value::Float(min + f64::from(n) * step)))
                    .collect(),
            )
        }
        _ => None,
    };
    if let Some(choices) = row.choices.clone().or(enumerated) {
        let mut chosen = None;
        ComboBox::from_id_salt(("game", key.as_str()))
            .selected_text(shown_value(&key, &current, t))
            .show_ui(ui, |ui| {
                for choice in choices {
                    if ui
                        .selectable_label(choice == current, shown_value(&key, &choice, t))
                        .clicked()
                    {
                        chosen = Some(choice);
                    }
                }
            });
        return chosen.filter(|choice| row.stored.used() != Some(choice));
    }
    let response = match (&row.ty, &current) {
        (SettingType::Bool, _) => {
            let mut on = current.as_bool().unwrap_or(false);
            let response = ui.checkbox(&mut on, "");
            return response.changed().then_some(Value::Boolean(on));
        }
        (
            SettingType::Int {
                min, max, or_zero, ..
            },
            _,
        ) => {
            let mut n = current.as_integer().unwrap_or(*min);
            let low = if *or_zero { 0 } else { *min };
            let response = ui.add(DragValue::new(&mut n).range(low..=*max));
            let response = if *or_zero {
                response.on_hover_text(t("launcher.game.none"))
            } else {
                response
            };
            if response.changed() {
                row.edit = Some(Value::Integer(n));
            }
            response
        }
        (SettingType::Float { min, max, step, .. }, _) => {
            let mut n = current
                .as_float()
                .or_else(|| current.as_integer().map(|n| n as f64))
                .unwrap_or(*min);
            let response = ui.add(egui::Slider::new(&mut n, *min..=*max).step_by(*step));
            if response.changed() {
                row.edit = Some(Value::Float(n));
            }
            response
        }
        (SettingType::Pair { min, max, .. }, Value::Array(sides)) => {
            let mut sides: Vec<i64> = sides.iter().filter_map(Value::as_integer).collect();
            sides.resize(2, *min);
            let inner = ui.horizontal(|ui| {
                let mut response: Option<egui::Response> = None;
                for side in &mut sides {
                    let next = ui.add(DragValue::new(side).range(*min..=*max));
                    response = Some(match response {
                        Some(previous) => previous.union(next),
                        None => next,
                    });
                }
                response
            });
            let response = inner.inner.unwrap_or(inner.response);
            if response.changed() {
                row.edit = Some(Value::Array(sides.into_iter().map(Value::Integer).collect()));
            }
            response
        }
        (SettingType::String { max_bytes, .. }, _) => {
            let mut text = current.as_str().unwrap_or_default().to_owned();
            let response = ui.add(TextEdit::singleline(&mut text).char_limit(*max_bytes));
            if response.changed() {
                row.edit = Some(Value::String(text));
            }
            response
        }
        _ => {
            ui.label(shown_value(&key, &current, t));
            return None;
        }
    };
    let settled = response.drag_stopped()
        || response.lost_focus()
        || (response.changed() && !response.dragged() && !response.has_focus());
    if settled {
        return row.edit.take().filter(|value| row.stored.used() != Some(value));
    }
    None
}

#[cfg(test)]
mod tests {
    use egui::{Color32, Context, RawInput, Theme};

    use super::{RAISED, TEXT, style};

    /// What the launcher looks like after a frame in which the system reports `system`.
    fn look(system: Option<Theme>) -> (Theme, Color32, Color32, Color32, Color32, Option<Color32>) {
        let ctx = Context::default();
        style(&ctx);
        let input = RawInput {
            system_theme: system,
            ..RawInput::default()
        };
        // No renderer here: drop the frame's font texture uploads deliberately.
        ctx.run_ui(input, |_| {}).textures_delta.clear();
        let visuals = &ctx.global_style().visuals;
        (
            ctx.theme(),
            visuals.strong_text_color(),
            visuals.widgets.inactive.bg_fill,
            visuals.widgets.inactive.weak_bg_fill,
            visuals.selection.bg_fill,
            visuals.override_text_color,
        )
    }

    #[test]
    fn lch_launcher_look_ignores_the_system_theme() {
        let dark = look(Some(Theme::Dark));
        assert_eq!(dark.0, Theme::Dark);
        assert_eq!(dark.2, RAISED);
        assert_eq!(dark.3, RAISED);
        assert_eq!(dark.4, Color32::from_rgb(77, 64, 51));
        assert_eq!(dark.5, Some(TEXT));
        assert_eq!(look(Some(Theme::Light)), dark, "system light theme");
        assert_eq!(look(None), dark, "no system theme");
    }

    /// The strong text (headings) stays light on the dark panels.
    #[test]
    fn lch_launcher_strong_text_is_light_under_a_light_system_theme() {
        let (_, strong, ..) = look(Some(Theme::Light));
        assert!(
            strong.r() > 200 && strong.g() > 200 && strong.b() > 200,
            "{strong:?}"
        );
    }
}
