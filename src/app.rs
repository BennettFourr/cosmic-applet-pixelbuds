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
use crate::buds::{self, Battery, Cell, Command, Event, Settings};

const ID: &str = "io.github.pixelbuds.CosmicApplet";
const ICON: &str = "audio-headphones-symbolic";

#[derive(Debug, Clone, PartialEq)]
enum Link {
    Searching,
    Connected(String),
    Disconnected(Option<String>),
}

pub struct Applet {
    core: Core,
    popup: Option<Id>,
    tx: Option<UnboundedSender<Command>>,
    link: Link,
    battery: Option<Battery>,
    settings: Settings,
}

#[derive(Debug, Clone)]
pub enum Message {
    PopupClosed(Id),
    Surface(cosmic::surface::Action<Message>),
    Buds(Event),
    SetAnc(AncState),
    CycleAnc,
    Write(SettingValue),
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
        };
        (applet, Task::none())
    }

    fn on_close_requested(&self, id: Id) -> Option<Message> {
        Some(Message::PopupClosed(id))
    }

    fn subscription(&self) -> Subscription<Message> {
        buds::subscription().map(Message::Buds)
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
                Event::Connected { name } => self.link = Link::Connected(name),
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

    fn tooltip(&self) -> String {
        match (&self.link, &self.battery) {
            (Link::Connected(name), Some(b)) => format!(
                "{name} — L {} · R {}",
                fmt_level(b.left),
                fmt_level(b.right)
            ),
            (Link::Connected(name), None) => name.clone(),
            _ => "Pixel Buds: not connected".into(),
        }
    }

    fn popup_view(&self) -> Element<'_, Message> {
        let header = match &self.link {
            Link::Connected(name) => text::heading(name.clone()),
            Link::Searching => text::heading("Looking for Pixel Buds…"),
            Link::Disconnected(_) => text::heading("Pixel Buds not connected"),
        };

        let mut content = widget::Column::new()
            .padding([8, 0])
            .spacing(4)
            .push(padded_control(header));

        let Link::Connected(_) = self.link else {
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
