//! The buds' Bluetooth audio profile: high-quality playback only (A2DP) or
//! headset mode with the microphone (HFP), read and switched through
//! PipeWire's `pactl`.
//!
//! A background thread runs `pactl subscribe` and re-reads the Bluetooth
//! cards whenever one changes, so switches made elsewhere (e.g. WirePlumber
//! moving to headset mode when a call starts) show up in the popup too.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};
use futures::channel::mpsc as fmpsc;
use futures::{SinkExt, StreamExt};
use serde_json::Value;

const RETRY_DELAY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A2DP: best codec available, no microphone.
    HighQuality,
    /// HFP/HSP: microphone on, low-bandwidth codec for both directions.
    Headset,
}

impl Mode {
    fn matches(self, profile: &str) -> bool {
        match self {
            Mode::HighQuality => profile.starts_with("a2dp-sink"),
            Mode::Headset => profile.starts_with("headset-head-unit"),
        }
    }

    fn of(profile: &str) -> Option<Mode> {
        [Mode::HighQuality, Mode::Headset]
            .into_iter()
            .find(|m| m.matches(profile))
    }
}

/// One Bluetooth audio card as PipeWire sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    /// e.g. `bluez_card.04_00_6E_D3_36_49`
    pub name: String,
    /// `None` when the card is off or on a profile we don't handle.
    pub mode: Option<Mode>,
    /// Codec of the active profile, e.g. "Opus" or "MSBC".
    pub codec: Option<String>,
}

/// The PipeWire card name for a Bluetooth address like `04:00:6E:D3:36:49`.
pub fn card_name(address: &str) -> String {
    format!("bluez_card.{}", address.replace(':', "_"))
}

pub fn subscription() -> cosmic::iced::Subscription<Vec<Card>> {
    cosmic::iced::Subscription::run(|| {
        cosmic::iced::stream::channel(4, async |mut out: fmpsc::Sender<Vec<Card>>| {
            let (tx, mut rx) = fmpsc::unbounded();
            std::thread::Builder::new()
                .name("pixelbuds-audio".into())
                .spawn(move || watch(tx))
                .expect("spawn audio thread");
            while let Some(cards) = rx.next().await {
                let _ = out.send(cards).await;
            }
        })
    })
}

/// Switches `card` to the highest-priority available profile for `mode`.
/// Runs on its own thread; the watcher reports the result.
pub fn set_mode(card: String, mode: Mode) {
    std::thread::spawn(move || {
        if let Err(e) = try_set_mode(&card, mode) {
            tracing::warn!(%card, ?mode, "switching audio profile failed: {e:#}");
        }
    });
}

fn try_set_mode(card: &str, mode: Mode) -> Result<()> {
    let cards = list_cards()?;
    let json = cards
        .iter()
        .find(|c| c["name"] == card)
        .context("card not found")?;
    let profile = json["profiles"]
        .as_object()
        .context("no profiles")?
        .iter()
        .filter(|(name, p)| mode.matches(name) && p["available"] != false)
        .max_by_key(|(_, p)| p["priority"].as_i64().unwrap_or(0))
        .map(|(name, _)| name.clone())
        .context("no matching profile available")?;
    let status = Command::new("pactl")
        .args(["set-card-profile", card, &profile])
        .status()
        .context("run pactl")?;
    anyhow::ensure!(status.success(), "pactl exited with {status}");
    Ok(())
}

fn watch(tx: fmpsc::UnboundedSender<Vec<Card>>) {
    let send = || match query() {
        Ok(cards) => tx.unbounded_send(cards).is_ok(),
        Err(e) => {
            tracing::debug!("reading audio cards failed: {e:#}");
            !tx.is_closed()
        }
    };
    loop {
        if !send() {
            return;
        }
        match Command::new("pactl")
            .arg("subscribe")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(mut child) => {
                let stdout = child.stdout.take().expect("piped stdout");
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if line.contains(" on card ") && !send() {
                        let _ = child.kill();
                        let _ = child.wait();
                        return;
                    }
                }
                let _ = child.wait();
            }
            Err(e) => tracing::warn!("pactl subscribe failed: {e}"),
        }
        std::thread::sleep(RETRY_DELAY);
    }
}

fn list_cards() -> Result<Vec<Value>> {
    let output = Command::new("pactl")
        .args(["--format=json", "list", "cards"])
        .stderr(Stdio::null())
        .output()
        .context("run pactl")?;
    anyhow::ensure!(output.status.success(), "pactl exited with {}", output.status);
    serde_json::from_slice(&output.stdout).context("parse pactl output")
}

fn query() -> Result<Vec<Card>> {
    Ok(list_cards()?
        .iter()
        .filter_map(|c| {
            let name = c["name"].as_str()?;
            if !name.starts_with("bluez_card.") {
                return None;
            }
            let active = c["active_profile"].as_str().unwrap_or("off");
            let codec = c["profiles"][active]["description"]
                .as_str()
                .and_then(codec_from_description);
            Some(Card {
                name: name.to_string(),
                mode: Mode::of(active),
                codec,
            })
        })
        .collect())
}

/// "High Fidelity Playback (A2DP Sink, codec Opus)" → "Opus"
fn codec_from_description(desc: &str) -> Option<String> {
    let rest = &desc[desc.find("codec ")? + "codec ".len()..];
    Some(rest.trim_end_matches(')').trim().to_string())
}
