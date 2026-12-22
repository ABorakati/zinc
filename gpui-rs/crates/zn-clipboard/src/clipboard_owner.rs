//! Copies that outlive Zinc on Linux.
//!
//! On Linux a copy is a promise: the app that copied hands the text over at every paste, so the
//! clipboard empties when that app closes. The citation picker closes right after a copy, so Zinc
//! starts itself once more with [`OWNER_ARG`] and that small process, which opens no window and no
//! library, keeps the copy until something else is copied.
//!
//! It offers the formatted text and the plain text together. On Wayland it uses the data-control
//! protocol (`ext_data_control_v1`, or the older `zwlr_data_control_v1`), which needs no window and
//! no keyboard focus. A Wayland desktop without either protocol (GNOME) passes X11 copies on to
//! every app, so there and on X11 the copy is an X11 selection.

use std::io::{Read, Write};
use std::os::unix::process::CommandExt as _;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

/// First argument that makes `zinc-gpui` keep a copy instead of starting the app.
pub const OWNER_ARG: &str = "--clipboard-owner";

const HTML: &str = "text/html";
/// Names under which Wayland and X11 apps ask for plain text.
const TEXT_TYPES: [&str; 5] = [
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "STRING",
    "TEXT",
];
/// How long to wait for the clipboard, or for the app that owns it, before giving up.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(2);

/// One copy: its plain text, and its formatted text when it has any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contents {
    plain: String,
    html: Option<String>,
}

impl Contents {
    pub fn new(plain: &str, html: Option<&str>) -> Self {
        Self {
            plain: plain.to_owned(),
            html: html.filter(|h| !h.trim().is_empty()).map(str::to_owned),
        }
    }

    /// Types offered to other apps, the richest first.
    fn types(&self) -> impl Iterator<Item = &'static str> {
        self.html.is_some().then_some(HTML).into_iter().chain(TEXT_TYPES)
    }

    /// What an app that asks for `mime` receives.
    fn get(&self, mime: &str) -> Option<&str> {
        if mime == HTML {
            self.html.as_deref()
        } else {
            TEXT_TYPES.contains(&mime).then_some(self.plain.as_str())
        }
    }

    /// The length of the plain text, the plain text, then the formatted text.
    fn write_to(&self, mut out: impl Write) -> std::io::Result<()> {
        out.write_all(&(self.plain.len() as u64).to_le_bytes())?;
        out.write_all(self.plain.as_bytes())?;
        out.write_all(self.html.as_deref().unwrap_or_default().as_bytes())
    }

    fn read_from(mut input: impl Read) -> Option<Self> {
        let mut len = [0u8; 8];
        input.read_exact(&mut len).ok()?;
        let mut rest = Vec::new();
        input.read_to_end(&mut rest).ok()?;
        let len = usize::try_from(u64::from_le_bytes(len)).ok()?;
        if len > rest.len() {
            return None;
        }
        let html = String::from_utf8(rest.split_off(len)).ok()?;
        let plain = String::from_utf8(rest).ok()?;
        Some(Self {
            plain,
            html: (!html.is_empty()).then_some(html),
        })
    }
}

/// Start the process that keeps `contents` on the clipboard. Returns once other apps can paste
/// it, or `false` when no clipboard could be reached.
pub fn spawn(contents: &Contents) -> bool {
    // The running program, also after an update replaced its file.
    let child = Command::new("/proc/self/exe")
        .arg0("zinc-clipboard")
        .arg(OWNER_ARG)
        .current_dir("/")
        // Closing the terminal Zinc was started from must not end the copy.
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(err) => {
            log::warn!("zinc clipboard: could not start the process that keeps a copy: {err}");
            return false;
        }
    };
    let (Some(stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return false;
    };
    let sent = contents.write_to(stdin).is_ok();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    // Also collects the process when the next copy ends it.
    let waiter = std::thread::Builder::new()
        .name("zinc-clipboard-wait".to_owned())
        .spawn(move || {
            let _ = tx.send(stdout.read_exact(&mut [0u8]).is_ok());
            let _ = child.wait();
        });
    sent && waiter.is_ok() && rx.recv_timeout(ANSWER_TIMEOUT).unwrap_or(false)
}

/// Keep the copy given on standard input until another app copies something. Runs in the process
/// started by [`spawn`] and returns its exit code.
pub fn run() -> i32 {
    let Some(contents) = Contents::read_from(std::io::stdin().lock()) else {
        return 2;
    };
    let contents = Arc::new(contents);
    let on_owned = || {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(b"1").and_then(|()| out.flush());
    };
    let has = |var: &str| std::env::var_os(var).is_some_and(|v| !v.is_empty());
    if has("WAYLAND_DISPLAY") && wayland::own(&contents, on_owned) {
        return 0;
    }
    if has("DISPLAY") && x11::own(&contents, on_owned).is_some() {
        return 0;
    }
    1
}

/// `(plain, html)` on the Wayland clipboard, or `None` when the desktop does not let an app
/// without keyboard focus read it.
pub fn read_wayland() -> Option<(Option<String>, Option<String>)> {
    wayland::read()
}

mod wayland {
    use std::fs::File;
    use std::io::{PipeReader, Read, Write};
    use std::os::fd::{AsFd, OwnedFd};
    use std::sync::Arc;

    use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
    use wayland_client::protocol::{wl_registry, wl_seat};
    use wayland_client::{
        Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop, event_created_child,
    };

    use super::{ANSWER_TIMEOUT, Contents, HTML, TEXT_TYPES};

    /// Keep `contents` on the clipboard until it is replaced. `false` when it never got there.
    pub(super) fn own(contents: &Arc<Contents>, on_owned: impl Fn()) -> bool {
        let Ok(conn) = Connection::connect_to_env() else {
            return false;
        };
        ext::own(&conn, contents, &on_owned)
            .or_else(|| wlr::own(&conn, contents, &on_owned))
            .unwrap_or(false)
    }

    pub(super) fn read() -> Option<(Option<String>, Option<String>)> {
        let conn = Connection::connect_to_env().ok()?;
        ext::read(&conn).or_else(|| wlr::read(&conn))
    }

    /// Hand one paste over. An app that is slow to read must not hold up the next one.
    fn send(contents: &Arc<Contents>, mime: String, fd: OwnedFd) {
        let contents = Arc::clone(contents);
        std::thread::spawn(move || {
            if let Some(text) = contents.get(&mime) {
                let _ = File::from(fd).write_all(text.as_bytes());
            }
        });
    }

    /// Everything the owning app writes to the pipe, unless it stalls.
    fn read_pipe(mut pipe: PipeReader) -> Option<String> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = tx.send(pipe.read_to_end(&mut bytes).is_ok().then_some(bytes));
        });
        let bytes = rx.recv_timeout(ANSWER_TIMEOUT).ok()??;
        (!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned())
    }

    /// The type to ask for: the formatted text's, and the plain text's.
    pub(super) fn wanted_types(offered: &[String]) -> (Option<&str>, Option<&str>) {
        let html = offered
            .iter()
            .map(String::as_str)
            .find(|t| *t == HTML || t.starts_with("text/html;"));
        let plain = TEXT_TYPES
            .into_iter()
            .find(|t| offered.iter().any(|o| o == t));
        (plain, html)
    }

    /// The two data-control protocols are the same under different names.
    macro_rules! data_control {
        ($module:ident, $protocol:path, $manager:ident, $device:ident, $source:ident, $offer:ident,
         $Manager:ident, $Device:ident, $Source:ident, $Offer:ident) => {
            mod $module {
                use super::*;
                use $protocol::{
                    $device::{self, $Device},
                    $manager::$Manager,
                    $offer::{self, $Offer},
                    $source::{self, $Source},
                };

                fn device<S>(globals: &GlobalList, qh: &QueueHandle<S>) -> Option<($Manager, $Device)>
                where
                    S: Dispatch<$Manager, ()>
                        + Dispatch<$Device, ()>
                        + Dispatch<wl_seat::WlSeat, ()>
                        + 'static,
                {
                    let manager: $Manager = globals.bind(qh, 1..=1, ()).ok()?;
                    let seat: wl_seat::WlSeat = globals.bind(qh, 1..=1, ()).ok()?;
                    let device = manager.get_data_device(&seat, qh, ());
                    Some((manager, device))
                }

                struct Owner {
                    contents: Arc<Contents>,
                    replaced: bool,
                }

                /// `None` when the desktop does not have this protocol.
                pub(super) fn own(
                    conn: &Connection,
                    contents: &Arc<Contents>,
                    on_owned: &dyn Fn(),
                ) -> Option<bool> {
                    let (globals, mut queue): (_, EventQueue<Owner>) =
                        registry_queue_init(conn).ok()?;
                    let qh = queue.handle();
                    let (manager, device) = device(&globals, &qh)?;
                    let source = manager.create_data_source(&qh, ());
                    for mime in contents.types() {
                        source.offer(mime.to_owned());
                    }
                    device.set_selection(Some(&source));
                    let mut owner = Owner {
                        contents: Arc::clone(contents),
                        replaced: false,
                    };
                    if queue.roundtrip(&mut owner).is_err() {
                        return Some(false);
                    }
                    on_owned();
                    while !owner.replaced && queue.blocking_dispatch(&mut owner).is_ok() {}
                    Some(true)
                }

                impl Dispatch<$Source, ()> for Owner {
                    fn event(
                        owner: &mut Self,
                        _: &$Source,
                        event: $source::Event,
                        _: &(),
                        _: &Connection,
                        _: &QueueHandle<Self>,
                    ) {
                        match event {
                            $source::Event::Send { mime_type, fd } => {
                                send(&owner.contents, mime_type, fd);
                            }
                            $source::Event::Cancelled => owner.replaced = true,
                            _ => {}
                        }
                    }
                }

                impl Dispatch<$Device, ()> for Owner {
                    fn event(
                        _: &mut Self,
                        _: &$Device,
                        event: $device::Event,
                        _: &(),
                        _: &Connection,
                        _: &QueueHandle<Self>,
                    ) {
                        // Offers of what other apps copy are of no use here.
                        if let $device::Event::DataOffer { id } = event {
                            id.destroy();
                        }
                    }
                    event_created_child!(Owner, $Device, [
                        $device::EVT_DATA_OFFER_OPCODE => ($Offer, ()),
                    ]);
                }

                #[derive(Default)]
                struct Reader {
                    /// Types of the offers seen so far, by the offer that has them.
                    types: Vec<($Offer, Vec<String>)>,
                    selection: Option<$Offer>,
                }

                /// `None` when the desktop does not have this protocol.
                pub(super) fn read(conn: &Connection) -> Option<(Option<String>, Option<String>)> {
                    let (globals, mut queue): (_, EventQueue<Reader>) =
                        registry_queue_init(conn).ok()?;
                    let _device = device(&globals, &queue.handle())?;
                    let mut reader = Reader::default();
                    queue.roundtrip(&mut reader).ok()?;
                    let Some(offer) = reader.selection.take() else {
                        return Some((None, None));
                    };
                    let types = reader
                        .types
                        .iter()
                        .find(|(o, _)| *o == offer)
                        .map_or(&[][..], |(_, types)| types.as_slice());
                    let receive = |mime: &str| {
                        let (pipe, writer) = std::io::pipe().ok()?;
                        offer.receive(mime.to_owned(), writer.as_fd());
                        conn.flush().ok()?;
                        drop(writer);
                        read_pipe(pipe)
                    };
                    let (plain, html) = wanted_types(types);
                    Some((plain.and_then(receive), html.and_then(receive)))
                }

                impl Dispatch<$Device, ()> for Reader {
                    fn event(
                        reader: &mut Self,
                        _: &$Device,
                        event: $device::Event,
                        _: &(),
                        _: &Connection,
                        _: &QueueHandle<Self>,
                    ) {
                        match event {
                            $device::Event::DataOffer { id } => reader.types.push((id, Vec::new())),
                            $device::Event::Selection { id } => reader.selection = id,
                            _ => {}
                        }
                    }
                    event_created_child!(Reader, $Device, [
                        $device::EVT_DATA_OFFER_OPCODE => ($Offer, ()),
                    ]);
                }

                impl Dispatch<$Offer, ()> for Reader {
                    fn event(
                        reader: &mut Self,
                        offer: &$Offer,
                        event: $offer::Event,
                        _: &(),
                        _: &Connection,
                        _: &QueueHandle<Self>,
                    ) {
                        if let $offer::Event::Offer { mime_type } = event
                            && let Some((_, types)) =
                                reader.types.iter_mut().find(|(o, _)| o.id() == offer.id())
                        {
                            types.push(mime_type);
                        }
                    }
                }

                delegate_noop!(Owner: ignore $Offer);
                delegate_noop!(Owner: ignore $Manager);
                delegate_noop!(Reader: ignore $Manager);
                delegate_noop!(Owner: ignore wl_seat::WlSeat);
                delegate_noop!(Reader: ignore wl_seat::WlSeat);

                impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Owner {
                    fn event(
                        _: &mut Self,
                        _: &wl_registry::WlRegistry,
                        _: wl_registry::Event,
                        _: &GlobalListContents,
                        _: &Connection,
                        _: &QueueHandle<Self>,
                    ) {
                    }
                }

                impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Reader {
                    fn event(
                        _: &mut Self,
                        _: &wl_registry::WlRegistry,
                        _: wl_registry::Event,
                        _: &GlobalListContents,
                        _: &Connection,
                        _: &QueueHandle<Self>,
                    ) {
                    }
                }
            }
        };
    }

    data_control!(
        ext,
        wayland_protocols::ext::data_control::v1::client,
        ext_data_control_manager_v1,
        ext_data_control_device_v1,
        ext_data_control_source_v1,
        ext_data_control_offer_v1,
        ExtDataControlManagerV1,
        ExtDataControlDeviceV1,
        ExtDataControlSourceV1,
        ExtDataControlOfferV1
    );
    data_control!(
        wlr,
        wayland_protocols_wlr::data_control::v1::client,
        zwlr_data_control_manager_v1,
        zwlr_data_control_device_v1,
        zwlr_data_control_source_v1,
        zwlr_data_control_offer_v1,
        ZwlrDataControlManagerV1,
        ZwlrDataControlDeviceV1,
        ZwlrDataControlSourceV1,
        ZwlrDataControlOfferV1
    );
}

mod x11 {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{
        Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
        SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, WindowClass,
    };
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;

    use super::Contents;

    fn intern(conn: &RustConnection, name: &str) -> Option<Atom> {
        Some(conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom)
    }

    /// Keep `contents` on the clipboard until it is replaced. `None` when it never got there.
    pub(super) fn own(contents: &Contents, on_owned: impl Fn()) -> Option<()> {
        let (conn, screen) = RustConnection::connect(None).ok()?;
        let window = conn.generate_id().ok()?;
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            conn.setup().roots[screen].root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )
        .ok()?;
        let clipboard = intern(&conn, "CLIPBOARD")?;
        let targets = intern(&conn, "TARGETS")?;
        let types: Vec<(Atom, &'static str)> = contents
            .types()
            .map(|mime| Some((intern(&conn, mime)?, mime)))
            .collect::<Option<_>>()?;
        let mut offered = vec![targets];
        offered.extend(types.iter().map(|(atom, _)| *atom));

        conn.set_selection_owner(window, clipboard, x11rb::CURRENT_TIME).ok()?;
        if conn.get_selection_owner(clipboard).ok()?.reply().ok()?.owner != window {
            return None;
        }
        on_owned();

        loop {
            let request = match conn.wait_for_event() {
                Ok(Event::SelectionRequest(request)) => request,
                Ok(Event::SelectionClear(_)) | Err(_) => return Some(()),
                Ok(_) => continue,
            };
            // Old clients leave the property out and mean the target.
            let property = if request.property == x11rb::NONE {
                request.target
            } else {
                request.property
            };
            let text = types
                .iter()
                .find(|(atom, _)| *atom == request.target)
                .and_then(|(_, mime)| contents.get(mime));
            let stored = if request.target == targets {
                conn.change_property32(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    AtomEnum::ATOM,
                    &offered,
                )
                .is_ok()
            } else if let Some(text) = text {
                conn.change_property8(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    request.target,
                    text.as_bytes(),
                )
                .is_ok()
            } else {
                false
            };
            let notify = SelectionNotifyEvent {
                response_type: SELECTION_NOTIFY_EVENT,
                sequence: 0,
                time: request.time,
                requestor: request.requestor,
                selection: request.selection,
                target: request.target,
                property: if stored { property } else { x11rb::NONE },
            };
            let _ = conn.send_event(false, request.requestor, EventMask::NO_EVENT, notify);
            let _ = conn.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = r##"<a href="#zn-cite:v1:muller2020">(Müller, 2020)</a>"##;

    #[test]
    fn a_rich_copy_offers_formatted_and_plain_text_each_under_its_own_type() {
        let rich = Contents::new("(Müller, 2020)", Some(LINK));
        assert_eq!(rich.types().next(), Some("text/html"));
        assert_eq!(rich.get("text/html"), Some(LINK));
        for mime in ["text/plain", "text/plain;charset=utf-8", "UTF8_STRING"] {
            assert!(rich.types().any(|t| t == mime));
            assert_eq!(
                rich.get(mime),
                Some("(Müller, 2020)"),
                "plain editors must never receive markup"
            );
        }
        assert_eq!(rich.get("image/png"), None);

        let plain = Contents::new("[@muller2020]", None);
        assert!(
            plain.types().all(|t| t != "text/html"),
            "a Markdown citation must not be offered as formatted text"
        );
        assert_eq!(plain.get("text/html"), None);
    }

    #[test]
    fn contents_reach_the_owner_process_unchanged() {
        for contents in [
            Contents::new("(Müller, 2020)\nline two", Some(LINK)),
            Contents::new("[@muller2020]", None),
            Contents::new("", Some(LINK)),
        ] {
            let mut wire = Vec::new();
            contents.write_to(&mut wire).unwrap();
            assert_eq!(Contents::read_from(wire.as_slice()), Some(contents));
        }
        assert_eq!(Contents::read_from(&9u64.to_le_bytes()[..]), None);
    }

    #[test]
    fn reading_prefers_utf8_text_and_accepts_html_with_parameters() {
        let offered = |types: &[&str]| types.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>();
        let browser = offered(&["text/plain", "text/html;charset=utf-8", "UTF8_STRING"]);
        assert_eq!(
            wayland::wanted_types(&browser),
            (Some("UTF8_STRING"), Some("text/html;charset=utf-8"))
        );
        assert_eq!(wayland::wanted_types(&offered(&["image/png"])), (None, None));
    }
}
