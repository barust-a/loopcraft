//! MIDI input through midir: the ports switched on in the settings window.
//!
//! midir calls back on a thread of its own for every message a port delivers. The callback keeps
//! only what LoopCraft takes (notes, controllers, pressure and sync, with when it arrived), hands
//! it over a channel with the port's name and wakes the window; the app takes them from there on its next frame, so nothing here
//! touches the project or the renderer.

use std::collections::BTreeMap;
#[cfg(not(target_os = "freebsd"))]
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};

use loopcraft_midi::sync::{CLOCKS_PER_QUARTER, SyncMessage};
use loopcraft_ui_egui::midi::MidiEvent;
#[cfg(not(target_os = "freebsd"))]
use loopcraft_ui_egui::midi::MidiInputHost;
#[cfg(not(target_os = "freebsd"))]
use midir::{Ignore, MidiInput, MidiInputConnection};

struct MidiInbox {
    /// Woken when something arrives: the window may be idle.
    ctx: egui::Context,
    tx: Sender<(Arc<str>, MidiEvent)>,
    rx: Receiver<(Arc<str>, MidiEvent)>,
}

#[cfg(not(target_os = "freebsd"))]
pub struct MidirIn {
    inbox: MidiInbox,
    /// The open ports; dropping a connection closes it.
    open: BTreeMap<Arc<str>, (midir::MidiInputPort, MidiInputConnection<()>)>,
}

/// A fresh client: midir gives one away with every connection it makes.
#[cfg(not(target_os = "freebsd"))]
fn client() -> Result<MidiInput, String> {
    let mut client = MidiInput::new("LoopCraft").map_err(|e| e.to_string())?;
    // System exclusive and active sensing would only be thrown away again; the clock is followed.
    client.ignore(Ignore::SysexAndActiveSense);
    Ok(client)
}

impl MidiInbox {
    fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::channel();
        Self { ctx, tx, rx }
    }

    /// Build the callback registered with midir. Each port owns its wake throttle and name.
    fn port_callback(&self, port_name: Arc<str>) -> impl FnMut(u64, &[u8], &mut ()) + Send + 'static + use<> {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let mut clocks = 0;
        move |micros: u64, message: &[u8], (): &mut ()| {
            let Some(event) = MidiEvent::parse_at(message, micros) else { return };
            // The clock comes 24 times a beat, and from some devices all the time: it wakes
            // the window once a beat, everything else at once.
            let wake = match event {
                MidiEvent::Sync { message: SyncMessage::Clock, .. } => {
                    clocks = (clocks + 1) % CLOCKS_PER_QUARTER;
                    clocks == 0
                }
                _ => true,
            };
            // The receiver is gone once the app is closing: nothing left to do with it.
            if tx.send((port_name.clone(), event)).is_ok() && wake {
                ctx.request_repaint();
            }
        }
    }

    fn poll_open<C>(&self, open: &BTreeMap<Arc<str>, C>) -> Vec<(Arc<str>, MidiEvent)> {
        self.rx.try_iter().filter(|(name, _)| open.get_key_value(name).is_some_and(|(current, _)| Arc::ptr_eq(current, name))).collect()
    }
}

#[cfg(not(target_os = "freebsd"))]
impl MidirIn {
    pub fn new(ctx: egui::Context) -> Self {
        MidirIn { inbox: MidiInbox::new(ctx), open: BTreeMap::new() }
    }
}

#[cfg(not(target_os = "freebsd"))]
impl MidiInputHost for MidirIn {
    fn ports(&self) -> Vec<String> {
        client().map(|c| c.ports().iter().filter_map(|port| c.port_name(port).ok()).collect()).unwrap_or_default()
    }

    fn open(&mut self, ports: &BTreeSet<String>, reopen: bool) -> (BTreeSet<String>, Result<(), String>) {
        self.open.retain(|name, _| !reopen && ports.contains(name.as_ref()));
        if ports.is_empty() {
            return (BTreeSet::new(), Ok(()));
        }
        let scanner = match client() {
            Ok(scanner) => scanner,
            Err(e) => return (self.open.keys().map(ToString::to_string).collect(), Err(e)),
        };
        let mut available = BTreeMap::new();
        for port in scanner.ports() {
            if let Ok(name) = scanner.port_name(&port)
                && ports.contains(&name)
            {
                available.entry(name).or_insert(port);
            }
        }
        reconcile(&mut self.open, available, |name, port| {
            client()?.connect(port, "loopcraft-in", self.inbox.port_callback(name), ()).map_err(|e| e.to_string())
        })
    }

    fn poll(&mut self) -> Vec<(Arc<str>, MidiEvent)> {
        self.inbox.poll_open(&self.open)
    }
}

/// Keep the callback and handle of each unchanged port. Each new callback gets a fresh Arc,
/// even when a replacement device has the same display name.
#[cfg(not(target_os = "freebsd"))]
fn reconcile<P: PartialEq, C>(
    open: &mut BTreeMap<Arc<str>, (P, C)>,
    available: BTreeMap<String, P>,
    mut connect: impl FnMut(Arc<str>, &P) -> Result<C, String>,
) -> (BTreeSet<String>, Result<(), String>) {
    open.retain(|name, (port, _)| available.get(name.as_ref()) == Some(port));
    let retained = open.keys().map(ToString::to_string).collect();
    let mut failed = Vec::new();
    for (name, port) in available {
        if !open.contains_key(name.as_str()) {
            let name = Arc::<str>::from(name);
            match connect(name.clone(), &port) {
                Ok(connection) => {
                    open.insert(name, (port, connection));
                }
                Err(e) => failed.push(format!("{name}: {e}")),
            }
        }
    }
    (retained, if failed.is_empty() { Ok(()) } else { Err(failed.join("; ")) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use loopcraft_project::PITCH_BEND;
    use loopcraft_ui_egui::midi::{MidiControl, MidiNote};

    #[cfg(not(target_os = "freebsd"))]
    #[test]
    fn retained_callbacks_deliver_releases_and_closed_callbacks_are_discarded() {
        let inbox = MidiInbox::new(egui::Context::default());
        let mut open = BTreeMap::new();
        let connect = |name, id: &u8| {
            if *id == 3 { Err("busy".into()) } else { Ok(inbox.port_callback(name)) }
        };
        let ports = |keys| BTreeMap::from([("Pads".into(), 1), ("Keys".into(), keys)]);
        reconcile(&mut open, ports(2), connect).1.unwrap();
        let pads = open.get_key_value("Pads").unwrap().0.clone();
        for key in [60, 64, 67] {
            open.get_mut("Keys").unwrap().1(0, &[0x90, key, 100], &mut ());
        }
        open.get_mut("Pads").unwrap().1(0, &[0x80, 60, 0], &mut ());
        // Keys is still requested, but its replacement cannot open.
        let (retained, error) = reconcile(&mut open, ports(3), connect);
        assert!(error.is_err());
        assert_eq!(retained, BTreeSet::from(["Pads".into()]));
        assert_eq!(inbox.poll_open(&open), [(pads.clone(), MidiEvent::Note(MidiNote { channel: 0, key: 60, vel: 0 }))]);

        reconcile(&mut open, ports(2), connect).1.unwrap();
        open.get_mut("Keys").unwrap().1(0, &[0x90, 67, 100], &mut ());
        reconcile(&mut open, BTreeMap::from([("Pads".into(), 1)]), connect).1.unwrap();
        reconcile(&mut open, ports(2), connect).1.unwrap();
        assert!(Arc::ptr_eq(&pads, open.get_key_value("Pads").unwrap().0));
        assert!(inbox.poll_open(&open).is_empty());
    }

    #[test]
    fn native_port_callback_delivers_channel_voice_events() {
        let input = MidiInbox::new(egui::Context::default());
        let keyboard: Arc<str> = Arc::from("Keyboard");
        let pads: Arc<str> = Arc::from("Pads");
        let open = BTreeMap::from([(keyboard.clone(), ()), (pads.clone(), ())]);
        let mut keys_in = input.port_callback(keyboard.clone());
        let mut pads_in = input.port_callback(pads.clone());

        // These are the closures passed to midir, driven with complete port messages instead
        // of opening a platform device. Poll the same queue used by the native host.
        keys_in(100, &[0x92, 60, 100], &mut ());
        pads_in(110, &[0xA5, 42, 64], &mut ());
        keys_in(120, &[0xD2, 32], &mut ());
        keys_in(130, &[0xE2, 0x23, 0x41], &mut ());
        pads_in(140, &[0xC5, 7], &mut ()); // Program changes are not delivered.
        keys_in(150, &[0x82, 60, 55], &mut ());

        assert_eq!(
            input.poll_open(&open),
            [
                (keyboard.clone(), MidiEvent::Note(MidiNote { channel: 2, key: 60, vel: 100 })),
                (pads, MidiEvent::Pressure { channel: 5, key: Some(42), value: 64.0 / 127.0 }),
                (keyboard.clone(), MidiEvent::Pressure { channel: 2, key: None, value: 32.0 / 127.0 }),
                (keyboard.clone(), MidiEvent::Control(MidiControl { channel: 2, cc: PITCH_BEND, value: 8355.0 / 16383.0 })),
                (keyboard, MidiEvent::Note(MidiNote { channel: 2, key: 60, vel: 0 })),
            ]
        );
        assert!(input.poll_open(&open).is_empty());
    }
}
