//! Background connection to Pixel Buds over the Maestro protocol.
//!
//! One long-lived task (run as an iced subscription) owns the Bluetooth
//! session. It waits until a compatible, already-connected Pixel Buds device
//! shows up, opens the Maestro RFCOMM channel, and then streams battery and
//! settings updates to the UI while executing [`Command`]s sent back from it.
//! Any error drops the connection and the loop starts over.

use std::time::Duration;

use anyhow::{Context, Result};
use bluer::rfcomm::{Profile, ProfileHandle, ReqError, Role, Stream};
use bluer::{Adapter, Address, Device, Session};
use futures::channel::mpsc as fmpsc;
use futures::{SinkExt, StreamExt};
use tokio::sync::mpsc;

use maestro::protocol::codec::Codec;
use maestro::protocol::types::{self, settings_rsp};
use maestro::protocol::utils;
use maestro::pwrpc::client::Client;
use maestro::service::MaestroService;
use maestro::service::settings::{self, AncState, AncrGestureLoop, SettingValue};

const PIXEL_BUDS_CLASS: u32 = 0x240404;
const PIXEL_BUDS2_CLASS: u32 = 0x244404;
const RETRY_DELAY: Duration = Duration::from_secs(5);

/// Battery level of one component; `None` when the buds don't report it
/// (e.g. the case while both buds are out of it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cell {
    pub level: Option<u8>,
    pub charging: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Battery {
    pub left: Cell,
    pub right: Cell,
    pub case: Cell,
}

/// The subset of settings the applet shows. `None` = not read yet.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Settings {
    pub anc: Option<AncState>,
    pub anc_loop: Option<AncrGestureLoop>,
    pub in_ear_detection: Option<bool>,
    pub multipoint: Option<bool>,
    pub conversation_detection: Option<bool>,
    pub touch_controls: Option<bool>,
}

impl Settings {
    fn apply(&mut self, value: SettingValue) {
        match value {
            SettingValue::CurrentAncrState(v) => self.anc = Some(v),
            SettingValue::AncrGestureLoop(v) => self.anc_loop = Some(v),
            SettingValue::OhdEnable(v) => self.in_ear_detection = Some(v),
            SettingValue::MultipointEnable(v) => self.multipoint = Some(v),
            SettingValue::SpeechDetection(v) => self.conversation_detection = Some(v),
            SettingValue::GestureEnable(v) => self.touch_controls = Some(v),
            _ => {}
        }
    }
}

#[derive(Debug, Clone)]
pub enum Event {
    /// Sent once at startup: the handle the UI uses to send commands.
    Ready(mpsc::UnboundedSender<Command>),
    Searching,
    Connected { name: String, address: String },
    Battery(Battery),
    Settings(Settings),
    Disconnected(Option<String>),
}

#[derive(Debug, Clone)]
pub enum Command {
    Write(SettingValue),
}

pub fn subscription() -> cosmic::iced::Subscription<Event> {
    cosmic::iced::Subscription::run(|| {
        cosmic::iced::stream::channel(16, async |mut out: fmpsc::Sender<Event>| {
            let (ev_tx, mut ev_rx) = fmpsc::unbounded();
            let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();

            // The maestro client isn't `Send`, so it lives on its own thread
            // with a single-threaded runtime; only plain messages cross over.
            std::thread::Builder::new()
                .name("pixelbuds-bt".into())
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("tokio runtime");
                    rt.block_on(backend(ev_tx, cmd_rx));
                })
                .expect("spawn bluetooth thread");

            let _ = out.send(Event::Ready(cmd_tx)).await;
            while let Some(ev) = ev_rx.next().await {
                let _ = out.send(ev).await;
            }
        })
    })
}

type Out = fmpsc::UnboundedSender<Event>;

async fn backend(out: Out, mut rx: mpsc::UnboundedReceiver<Command>) {
    loop {
        let _ = out.unbounded_send(Event::Searching);
        let err = run_once(&out, &mut rx).await.err();
        if let Some(e) = &err {
            tracing::warn!("buds session ended: {e:#}");
        }
        let _ = out.unbounded_send(Event::Disconnected(err.map(|e| format!("{e:#}"))));
        tokio::time::sleep(RETRY_DELAY).await;
    }
}

async fn run_once(
    out: &Out,
    rx: &mut mpsc::UnboundedReceiver<Command>,
) -> Result<()> {
    let session = Session::new().await.context("bluez session")?;
    let adapter = session.default_adapter().await.context("bluetooth adapter")?;

    // Only talk to buds that are already connected for audio: never try to
    // pull them away from a phone.
    let dev = loop {
        if let Some(dev) = find_connected_buds(&adapter).await? {
            break dev;
        }
        tokio::time::sleep(RETRY_DELAY).await;
    };
    let name = dev.alias().await.unwrap_or_else(|_| "Pixel Buds".into());

    let stream = connect_rfcomm(&session, &dev).await.context("maestro rfcomm")?;
    let mut client = Client::new(Codec::new().wrap(stream));
    let handle = client.handle();
    let channel = utils::resolve_channel(&mut client).await.context("resolve channel")?;

    tracing::info!(%name, channel, "maestro connected");
    let address = dev.address().to_string();
    let _ = out.unbounded_send(Event::Connected { name, address });

    let worker = async {
        let mut svc = MaestroService::new(handle, channel);
        let mut state = Settings::default();

        // Initial snapshot; individual failures are tolerated so one
        // unsupported setting doesn't take the whole applet down.
        for id in [
            settings::SettingId::CurrentAncrState,
            settings::SettingId::AncrGestureLoop,
            settings::SettingId::OhdEnable,
            settings::SettingId::MultipointEnable,
            settings::SettingId::SpeechDetection,
            settings::SettingId::GestureEnable,
        ] {
            match svc.read_setting_var(id).await {
                Ok(v) => state.apply(v),
                Err(e) => tracing::debug!(?id, "read failed: {e}"),
            }
        }
        tracing::info!(?state, "initial settings");
        out.unbounded_send(Event::Settings(state)).ok();

        let mut runtime = svc.subscribe_to_runtime_info()?;
        let mut changes = svc.subscribe_to_settings_changes()?;
        let mut runtime = runtime.stream();
        let mut changes = changes.stream();

        loop {
            tokio::select! {
                info = runtime.next() => {
                    let info = info.context("runtime stream closed")??;
                    let b = battery_from(&info);
                    tracing::info!(?b, "battery");
                    out.unbounded_send(Event::Battery(b)).ok();
                }
                rsp = changes.next() => {
                    let rsp = rsp.context("settings stream closed")??;
                    if let Some(v) = setting_from_rsp(rsp) {
                        state.apply(v);
                        out.unbounded_send(Event::Settings(state)).ok();
                    }
                }
                cmd = rx.recv() => {
                    let Some(Command::Write(value)) = cmd else { break };
                    svc.write_setting(value.clone()).await?;
                    // Optimistic: the change stream doesn't always echo our own writes.
                    state.apply(value);
                    out.unbounded_send(Event::Settings(state)).ok();
                }
            }
        }
        anyhow::Ok(())
    };

    tokio::select! {
        res = client.run() => { res?; anyhow::bail!("client terminated") }
        res = worker => res,
    }
}

async fn find_connected_buds(adapter: &Adapter) -> Result<Option<Device>> {
    for addr in adapter.device_addresses().await? {
        let dev = adapter.device(addr)?;
        let class = dev.class().await?.unwrap_or(0);
        if class != PIXEL_BUDS_CLASS && class != PIXEL_BUDS2_CLASS {
            continue;
        }
        if !dev.is_connected().await.unwrap_or(false) {
            continue;
        }
        let uuids = dev.uuids().await?.unwrap_or_default();
        if uuids.contains(&maestro::UUID) {
            return Ok(Some(dev));
        }
    }
    Ok(None)
}

async fn connect_rfcomm(session: &Session, dev: &Device) -> Result<Stream> {
    let profile = Profile {
        uuid: maestro::UUID,
        role: Some(Role::Client),
        require_authentication: Some(false),
        require_authorization: Some(false),
        auto_connect: Some(false),
        ..Default::default()
    };
    let mut handle = session.register_profile(profile).await?;

    let (_, stream) = tokio::try_join!(
        async {
            dev.connect_profile(&maestro::UUID).await?;
            anyhow::Ok(())
        },
        accept_from(&mut handle, dev.address()),
    )?;
    Ok(stream)
}

async fn accept_from(handle: &mut ProfileHandle, address: Address) -> Result<Stream> {
    while let Some(req) = handle.next().await {
        if req.device() == address {
            return Ok(req.accept()?);
        }
        req.reject(ReqError::Rejected);
    }
    anyhow::bail!("profile closed before buds connected")
}

fn battery_from(info: &types::RuntimeInfo) -> Battery {
    let cell = |c: Option<&types::DeviceBatteryInfo>| Cell {
        level: c.map(|c| c.level.clamp(0, 100) as u8),
        charging: c.is_some_and(|c| c.state == 2),
    };
    let b = info.battery_info.as_ref();
    Battery {
        left: cell(b.and_then(|b| b.left.as_ref())),
        right: cell(b.and_then(|b| b.right.as_ref())),
        case: cell(b.and_then(|b| b.case.as_ref())),
    }
}

fn setting_from_rsp(rsp: types::SettingsRsp) -> Option<SettingValue> {
    let settings_rsp::ValueOneof::Value(v) = rsp.value_oneof?;
    Some(v.value_oneof?.into())
}
