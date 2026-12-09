use cosmic::app::{Core, Task};
use cosmic::iced::window::Id;
use cosmic::iced::{Alignment, Length, Rectangle, Subscription};
use cosmic::surface::action::{app_popup, destroy_popup};
use cosmic::applet::padded_control;
use cosmic::widget::{self, button, divider, text, toggler};
use cosmic::Element;
use tokio::sync::mpsc::UnboundedSender;

use maestro::service::settings::{AncState, SettingValue};

use crate::anc::next_anc_mode;
use crate::audio::{self, Mode};
use crate::buds::{self, Battery, Cell, Command, Event, Settings};

const ID: &str = "io.github.pixelbuds.CosmicApplet";
const ICON: &str = "audio-headphones-symbolic";

#[derive(Debug, Clone, PartialEq)]
enum Link {
    Searching,
    /// Name and Bluetooth address.
    Connected(String, String),
    Disconnected(Option<String>),
}

pub struct Applet {
    core: Core,
    popup: Option<Id>,
    tx: Option<UnboundedSender<Command>>,
    link: Link,
    battery: Option<Battery>,
    settings: Settings,
    /// All Bluetooth audio cards PipeWire knows about.
    audio_cards: Vec<audio::Card>,
}

#[derive(Debug, Clone)]
pub enum Message {
    PopupClosed(Id),
    Surface(cosmic::surface::Action<Message>),
    Buds(Event),
    SetAnc(AncState),
    CycleAnc,
    Write(SettingValue),
    Audio(Vec<audio::Card>),
    SetAudio(Mode),
}

impl cosmic::Application for Applet {
    type Executor = cosmic::executor::Default;
    type Flags = ();
    type Message = Message;
    const APP_ID: &'static str = ID;

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(core: Core, _flags: ()) -> (Self, Task<Message>) {
        let applet = Applet {
            core,
            popup: None,
            tx: None,
            link: Link::Searching,
            battery: None,
            settings: Settings::default(),
            audio_cards: Vec::new(),
        };
        (applet, Task::none())
    }

    fn on_close_requested(&self, id: Id) -> Option<Message> {
        Some(Message::PopupClosed(id))
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            buds::subscription().map(Message::Buds),
            audio::subscription().map(Message::Audio),
        ])
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::PopupClosed(id) => {
                if self.popup == Some(id) {
                    self.popup = None;
                }
            }
            Message::Surface(a) => {
                return cosmic::task::message(cosmic::Action::Surface(a));
            }
            Message::Buds(ev) => match ev {
                Event::Ready(tx) => self.tx = Some(tx),
                Event::Searching => self.link = Link::Searching,
                Event::Connected { name, address } => {
                    self.link = Link::Connected(name, address)
                }
                Event::Battery(b) => self.battery = Some(b),
                Event::Settings(s) => self.settings = s,
                Event::Disconnected(err) => {
                    self.link = Link::Disconnected(err);
                    self.battery = None;
                    self.settings = Settings::default();
                }
            },
            Message::SetAnc(state) => self.send(SettingValue::CurrentAncrState(state)),
            Message::CycleAnc => {
                if let Some(next) = next_anc_mode(self.settings.anc, self.settings.anc_loop) {
                    self.send(SettingValue::CurrentAncrState(next));
                }
            }
            Message::Write(v) => self.send(v),
            Message::Audio(cards) => self.audio_cards = cards,
            Message::SetAudio(mode) => {
                if let Some(card) = self.audio_card_mut() {
                    if card.mode != Some(mode) {
                        // Optimistic; the watcher confirms with the real codec.
                        card.mode = Some(mode);
                        card.codec = None;
                        audio::set_mode(card.name.clone(), mode);
                    }
                }
            }
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        let have_popup = self.popup;
        let btn = self
            .core
            .applet
            .icon_button(ICON)
            .on_press_with_rectangle(move |offset, bounds| {
                if let Some(id) = have_popup {
                    return Message::Surface(destroy_popup(id));
                }
                Message::Surface(app_popup::<Applet>(
                    |_| Default::default(),
                    move |state: &mut Applet| {
                        let new_id = Id::unique();
                        state.popup = Some(new_id);
                        let mut popup_settings = state.core.applet.get_popup_settings(
                            state.core.main_window_id().unwrap(),
                            new_id,
                            None,
                            None,
                            None,
                        );
                        popup_settings.positioner.anchor_rect = Rectangle {
                            x: (bounds.x - offset.x) as i32,
                            y: (bounds.y - offset.y) as i32,
                            width: bounds.width as i32,
                            height: bounds.height as i32,
                        };
                        popup_settings
                    },
                    Some(Box::new(|state: &Applet| {
                        Element::from(state.core.applet.popup_container(state.popup_view()))
                            .map(cosmic::Action::App)
                    })),
                ))
            });

        // Middle-click the panel icon to cycle noise control without opening the popup.
        let btn = widget::mouse_area(btn).on_middle_press(Message::CycleAnc);

        Element::from(self.core.applet.applet_tooltip::<Message>(
            btn,
            self.tooltip(),
            self.popup.is_some(),
            Message::Surface,
            None,
        ))
    }

    fn view_window(&self, _id: Id) -> Element<'_, Message> {
        "".into()
    }

    fn style(&self) -> Option<cosmic::iced::theme::Style> {
        Some(cosmic::applet::style())
    }
}

impl Applet {
    fn send(&mut self, value: SettingValue) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Command::Write(value));
        }
    }

    fn audio_card(&self) -> Option<&audio::Card> {
        let Link::Connected(_, address) = &self.link else { return None };
        let name = audio::card_name(address);
        self.audio_cards.iter().find(|c| c.name == name)
    }

    fn audio_card_mut(&mut self) -> Option<&mut audio::Card> {
        let Link::Connected(_, address) = &self.link else { return None };
        let name = audio::card_name(address);
        self.audio_cards.iter_mut().find(|c| c.name == name)
    }

    fn tooltip(&self) -> String {
        match (&self.link, &self.battery) {
            (Link::Connected(name, _), Some(b)) => format!(
                "{name} — L {} · R {}",
                fmt_level(b.left),
                fmt_level(b.right)
            ),
            (Link::Connected(name, _), None) => name.clone(),
            _ => "Pixel Buds: not connected".into(),
        }
    }

    fn popup_view(&self) -> Element<'_, Message> {
        let header = match &self.link {
            Link::Connected(name, _) => text::heading(name.clone()),
            Link::Searching => text::heading("Looking for Pixel Buds…"),
            Link::Disconnected(_) => text::heading("Pixel Buds not connected"),
        };

        let mut content = widget::Column::new()
            .padding([8, 0])
            .spacing(4)
            .push(padded_control(header));

        let Link::Connected(..) = self.link else {
            let hint = match &self.link {
                Link::Disconnected(Some(err)) => format!("Retrying… ({err})"),
                _ => "Connect your buds in Bluetooth settings.".into(),
            };
            return content.push(padded_control(text::caption(hint))).into();
        };

        // Battery
        if let Some(b) = self.battery {
            content = content.push(padded_control(
                widget::Row::new()
                    .push(battery_cell("Left", b.left))
                    .push(battery_cell("Right", b.right))
                    .push(battery_cell("Case", b.case)),
            ));
        }

        // Noise control: 2×2 grid so every label fits the 360px popup.
        let anc_button = |mode: AncState, label: &'static str| {
            let b = if self.settings.anc == Some(mode) {
                button::suggested(label)
            } else {
                button::standard(label)
            };
            b.on_press(Message::SetAnc(mode)).width(Length::Fill)
        };
        let grid = widget::Column::new()
            .spacing(8)
            .push(
                widget::Row::new()
                    .spacing(8)
                    .push(anc_button(AncState::Active, "Noise cancel"))
                    .push(anc_button(AncState::Adaptive, "Adaptive")),
            )
            .push(
                widget::Row::new()
                    .spacing(8)
                    .push(anc_button(AncState::Aware, "Transparency"))
                    .push(anc_button(AncState::Off, "Off")),
            );
        content = content
            .push(padded_control(divider::horizontal::default()))
            .push(padded_control(text::caption_heading("Noise control")))
            .push(padded_control(grid))
            .push(padded_control(divider::horizontal::default()));

        // Audio mode: A2DP (playback only) vs HFP (mic on, lower quality).
        if let Some(card) = self.audio_card() {
            let mode_button = |mode: Mode, label: &'static str| {
                let b = if card.mode == Some(mode) {
                    button::suggested(label)
                } else {
                    button::standard(label)
                };
                b.on_press(Message::SetAudio(mode)).width(Length::Fill)
            };
            let codec = card.codec.as_deref().map(|c| format!(" · {c}")).unwrap_or_default();
            let hint = match card.mode {
                Some(Mode::HighQuality) => format!("High-quality audio, mic off{codec}"),
                Some(Mode::Headset) => format!("Mic on, lower-quality audio{codec}"),
                None => "Audio is off".into(),
            };
            content = content
                .push(padded_control(text::caption_heading("Audio mode")))
                .push(padded_control(
                    widget::Row::new()
                        .spacing(8)
                        .push(mode_button(Mode::HighQuality, "High quality"))
                        .push(mode_button(Mode::Headset, "Headset + mic")),
                ))
                .push(padded_control(text::caption(hint)))
                .push(padded_control(divider::horizontal::default()));
        }

        // Extras: plain label + switch rows, like the system applets.
        let s = self.settings;
        let toggles: [(&str, Option<bool>, fn(bool) -> SettingValue); 4] = [
            ("In-ear detection", s.in_ear_detection, SettingValue::OhdEnable),
            ("Conversation detection", s.conversation_detection, SettingValue::SpeechDetection),
            ("Multipoint", s.multipoint, SettingValue::MultipointEnable),
            ("Touch controls", s.touch_controls, SettingValue::GestureEnable),
        ];
        for (label, value, make) in toggles {
            let Some(on) = value else { continue };
            content = content.push(padded_control(
                widget::Row::new()
                    .align_y(Alignment::Center)
                    .push(text::body(label).width(Length::Fill))
                    .push(toggler(on).on_toggle(move |v| Message::Write(make(v)))),
            ));
        }

        content.width(Length::Fill).into()
    }
}

fn fmt_level(c: Cell) -> String {
    match c.level {
        Some(l) => format!("{l}%"),
        None => "—".into(),
    }
}

fn battery_cell(label: &str, c: Cell) -> Element<'_, Message> {
    let caption = if c.charging {
        format!("{label} · charging")
    } else {
        label.to_string()
    };
    widget::Column::new()
        .align_x(Alignment::Center)
        .width(Length::Fill)
        .spacing(2)
        .push(text::title4(fmt_level(c)))
        .push(text::caption(caption))
        .into()
}
