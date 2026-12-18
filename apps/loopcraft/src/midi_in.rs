//! MIDI input through midir: the ports switched on in the settings window.
//!
//! midir calls back on a thread of its own for every message a port delivers. The callback keeps
//! only what LoopCraft takes (notes, controllers, pressure and sync, with when it arrived), hands
//! it over a channel with the port's name and wakes the window; the app takes them from there on its next frame, so nothing here
//! touches the project or the renderer.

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

enum Arrival {
    Midi(Arc<str>, MidiEvent),
    Key(egui::Key, bool),
}

struct MidiInbox {
    /// Woken when something arrives: the window may be idle.
    ctx: egui::Context,
    tx: Sender<Arrival>,
    rx: Receiver<Arrival>,
    key_positions: Vec<(egui::Key, bool, usize)>,
}

#[cfg(not(target_os = "freebsd"))]
pub struct MidirIn {
    inbox: MidiInbox,
    /// The open ports; dropping a connection closes it.
    open: Vec<MidiInputConnection<()>>,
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
        Self { ctx, tx, rx, key_positions: Vec::new() }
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
            if tx.send(Arrival::Midi(port_name.clone(), event)).is_ok() && wake {
                ctx.request_repaint();
            }
        }
    }

    fn poll(&mut self) -> Vec<(Arc<str>, MidiEvent)> {
        self.key_positions.clear();
        let mut midi = Vec::new();
        for arrival in self.rx.try_iter() {
            match arrival {
                Arrival::Midi(port, message) => midi.push((port, message)),
                Arrival::Key(key, pressed) => self.key_positions.push((key, pressed, midi.len())),
            }
        }
        midi
    }
}

#[cfg(not(target_os = "freebsd"))]
impl MidirIn {
    pub fn new(ctx: egui::Context, window: winit::window::WindowId, keys: &WindowKeys) -> Self {
        let inbox = MidiInbox::new(ctx);
        keys.0.replace(Some((window, inbox.tx.clone())));
        MidirIn { inbox, open: Vec::new() }
    }
}

#[cfg(not(target_os = "freebsd"))]
impl MidiInputHost for MidirIn {
    fn ports(&self) -> Vec<String> {
        client().map(|c| c.ports().iter().filter_map(|port| c.port_name(port).ok()).collect()).unwrap_or_default()
    }

    fn open(&mut self, ports: &BTreeSet<String>) -> Result<(), String> {
        self.open.clear();
        let mut failed = Vec::new();
        for name in ports {
            let client = client()?;
            let Some(port) = client.ports().into_iter().find(|port| client.port_name(port).is_ok_and(|n| n == *name)) else { continue };
            let heard = self.inbox.port_callback(Arc::from(name.as_str()));
            match client.connect(&port, "loopcraft-in", heard, ()) {
                Ok(connection) => self.open.push(connection),
                Err(e) => failed.push(format!("{name}: {e}")),
            }
        }
        if failed.is_empty() { Ok(()) } else { Err(failed.join("; ")) }
    }

    fn poll(&mut self) -> Vec<(Arc<str>, MidiEvent)> {
        self.inbox.poll()
    }

    fn take_key_positions(&mut self) -> Vec<(egui::Key, bool, usize)> {
        std::mem::take(&mut self.inbox.key_positions)
    }
}

#[cfg(not(target_os = "freebsd"))]
pub use window_keys::WindowKeys;

#[cfg(not(target_os = "freebsd"))]
mod window_keys {
    use super::Arrival;
    use std::{cell::RefCell, rc::Rc, sync::mpsc::Sender};
    use winit::{
        application::ApplicationHandler,
        event::{DeviceEvent, DeviceId, StartCause, WindowEvent},
        event_loop::{ActiveEventLoop, EventLoop},
        keyboard::{Key, PhysicalKey},
        platform::run_on_demand::EventLoopExtRunOnDemand,
        window::WindowId,
    };

    type KeySender = (WindowId, Sender<Arrival>);

    /// Observe the root window's keyboard edges before eframe batches them for egui.
    /// MIDI and keyboard producers enqueue into the same receiver, without comparing clocks.
    #[derive(Clone, Default)]
    pub struct WindowKeys(pub(super) Rc<RefCell<Option<KeySender>>>);

    impl WindowKeys {
        pub fn run(self, title: &str, options: eframe::NativeOptions, create: eframe::AppCreator<'_>) -> eframe::Result {
            let mut events = EventLoop::with_user_event().build()?;
            with_startup_result(create, |create| {
                let app = eframe::create_native(title, options, create, &events);
                events.run_app_on_demand(&mut OrderedWindow { app, keys: self }).map_err(Into::into)
            })
        }
    }

    // create_native exposes only the event handler. A window or graphics error exits the
    // loop before the app creator runs, even when winit itself returns success.
    fn with_startup_result(create: eframe::AppCreator<'_>, run: impl FnOnce(eframe::AppCreator<'_>) -> eframe::Result) -> eframe::Result {
        let mut startup = None;
        run(Box::new(|cc| match create(cc) {
            Ok(app) => {
                startup = Some(Ok(()));
                Ok(app)
            }
            Err(error) => {
                let message = error.to_string();
                startup = Some(Err(eframe::Error::AppCreation(error)));
                Err(message.into())
            }
        }))?;
        startup.unwrap_or_else(|| Err(eframe::Error::AppCreation("Could not initialize the desktop window or graphics renderer".into())))
    }

    #[test]
    fn desktop_startup_requires_successful_app_creation() {
        struct App;
        impl eframe::App for App {
            fn ui(&mut self, _: &mut egui::Ui, _: &mut eframe::Frame) {}
        }
        let close = |create: eframe::AppCreator<'_>| {
            let _ = create(&eframe::CreationContext::_new_kittest(egui::Context::default()));
            Ok(())
        };
        assert!(with_startup_result(Box::new(|_| Ok(Box::new(App))), |_| Ok(())).is_err());
        assert!(with_startup_result(Box::new(|_| Err("forced failure".into())), close).unwrap_err().to_string().contains("forced failure"));
        assert!(with_startup_result(Box::new(|_| Ok(Box::new(App))), close).is_ok());
    }

    struct OrderedWindow<'a> {
        app: eframe::EframeWinitApplication<'a>,
        keys: WindowKeys,
    }

    impl ApplicationHandler<eframe::UserEvent> for OrderedWindow<'_> {
        fn window_event(&mut self, events: &ActiveEventLoop, window: WindowId, event: WindowEvent) {
            if let WindowEvent::KeyboardInput { event: edge, is_synthetic, .. } = &event
                && !(*is_synthetic && edge.state.is_pressed())
                && let Some((root, tx)) = self.keys.0.borrow().as_ref()
                && *root == window
            {
                // egui uses the logical key with a physical fallback for non-Latin layouts.
                let logical = match &edge.logical_key {
                    Key::Character(text) => egui::Key::from_name(text),
                    Key::Named(name) => egui::Key::from_name(&format!("{name:?}")),
                    _ => None,
                };
                let key = logical.or_else(|| match edge.physical_key {
                    PhysicalKey::Code(code) => egui::Key::from_name(&format!("{code:?}")),
                    _ => None,
                });
                if let Some(key) = key {
                    let _ = tx.send(Arrival::Key(key, edge.state.is_pressed()));
                }
            }
            self.app.window_event(events, window, event);
        }

        fn resumed(&mut self, events: &ActiveEventLoop) {
            self.app.resumed(events);
        }
        fn new_events(&mut self, events: &ActiveEventLoop, cause: StartCause) {
            self.app.new_events(events, cause);
        }
        fn user_event(&mut self, events: &ActiveEventLoop, event: eframe::UserEvent) {
            self.app.user_event(events, event);
        }
        fn device_event(&mut self, events: &ActiveEventLoop, device: DeviceId, event: DeviceEvent) {
            self.app.device_event(events, device, event);
        }
        fn about_to_wait(&mut self, events: &ActiveEventLoop) {
            self.app.about_to_wait(events);
        }
        fn suspended(&mut self, events: &ActiveEventLoop) {
            self.app.suspended(events);
        }
        fn exiting(&mut self, events: &ActiveEventLoop) {
            self.app.exiting(events);
        }
        fn memory_warning(&mut self, events: &ActiveEventLoop) {
            self.app.memory_warning(events);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loopcraft_project::PITCH_BEND;
    use loopcraft_ui_egui::midi::{MidiControl, MidiNote};

    #[test]
    fn native_port_callback_delivers_channel_voice_events() {
        let mut input = MidiInbox::new(egui::Context::default());
        let keyboard: Arc<str> = Arc::from("Keyboard");
        let pads: Arc<str> = Arc::from("Pads");
        let mut keys_in = input.port_callback(keyboard.clone());
        let mut pads_in = input.port_callback(pads.clone());

        // These are the closures passed to midir, driven with complete port messages instead
        // of opening a platform device. Poll the same queue used by the native host.
        keys_in(100, &[0x92, 60, 100], &mut ());
        input.tx.send(Arrival::Key(egui::Key::Slash, true)).unwrap();
        pads_in(110, &[0xA5, 42, 64], &mut ());
        keys_in(120, &[0xD2, 32], &mut ());
        keys_in(130, &[0xE2, 0x23, 0x41], &mut ());
        pads_in(140, &[0xC5, 7], &mut ()); // Program changes are not delivered.
        keys_in(150, &[0x82, 60, 55], &mut ());

        assert_eq!(
            input.poll(),
            [
                (keyboard.clone(), MidiEvent::Note(MidiNote { channel: 2, key: 60, vel: 100 })),
                (pads, MidiEvent::Pressure { channel: 5, key: Some(42), value: 64.0 / 127.0 }),
                (keyboard.clone(), MidiEvent::Pressure { channel: 2, key: None, value: 32.0 / 127.0 }),
                (keyboard.clone(), MidiEvent::Control(MidiControl { channel: 2, cc: PITCH_BEND, value: 8355.0 / 16383.0 })),
                (keyboard, MidiEvent::Note(MidiNote { channel: 2, key: 60, vel: 0 })),
            ]
        );
        assert_eq!(input.key_positions, [(egui::Key::Slash, true, 1)]);
        assert!(input.poll().is_empty());
        assert!(input.key_positions.is_empty());
    }
}
