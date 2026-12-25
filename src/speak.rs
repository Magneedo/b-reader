//! Screen readers on Linux: what the window shows, told over AT-SPI. Nothing
//! is prepared until one runs.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::time::Duration;

use brenreader::app::NAME;
use brenreader::ui::{Id, PLAIN, Rect, Ui, WRITE};

use crate::dbus::{Bus, CALL, Message, Value, Value::*, any, text};

/// What a screen reader wants from the app.
pub enum Wish {
    Listen(bool),
    Press(Id),
    Focus(Id),
}

const ROOT: &str = "/org/a11y/atspi/accessible/";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const A11Y: &str = "org.a11y.Bus";
const PLACE: &str = "/org/a11y/bus";
const REGISTRY: &str = "org.a11y.atspi.Registry";

// Numbers of AT-SPI.
const FRAME: u32 = 23;
const LABEL: u32 = 29;
const BUTTON: u32 = 43;
const APPLICATION: u32 = 75;
const ENTRY: u32 = 79;
const ACTIVE: u32 = 1;
const FOCUSED: u32 = 12;

/// Something on screen. The app is the first, its window the second and the
/// parent of all others.
#[derive(Clone, PartialEq)]
struct Node {
    /// Its name on the bus. Other words make another node, so that nobody has
    /// to be told of changes to one.
    key: u64,
    id: Id,
    role: u32,
    name: String,
    /// In pixels of the window.
    area: [i32; 4],
    /// What is in a text field, and characters before the cursor.
    typed: Option<(String, i32)>,
}

/// What is on screen.
struct Shown {
    nodes: Vec<Node>,
    focus: u64,
    /// Where the window is on the screen, if that can be known.
    origin: (i32, i32),
    toast: Option<String>,
}

/// What the thread that speaks hears of. The numbers tell one connection from
/// another.
enum News {
    Wanted(bool),
    Joined(u32, Bus),
    /// A message; the end of the sender means that it is dealt with.
    Heard(u32, Message, SyncSender<()>),
    Gone(u32),
    Active(bool),
    Show(Shown),
}

struct State {
    bus: Option<Bus>,
    wanted: bool,
    turn: u32,
    /// The node above the app, in the program that keeps all apps.
    parent: Value,
    number: i32,
    active: bool,
    shown: Shown,
}

/// The window's end: nothing here waits for anybody.
pub struct Voice(Sender<News>);

fn node(key: u64, role: u32) -> Node {
    Node {
        key,
        id: 0,
        role,
        name: NAME.into(),
        area: [0; 4],
        typed: None,
    }
}

fn nowhere() -> Value {
    Struct(vec![text(""), Path("/org/a11y/atspi/null".into())])
}

fn path(key: u64) -> String {
    match key {
        0 => format!("{ROOT}root"),
        _ => format!("{ROOT}{key}"),
    }
}

impl State {
    /// How others are told of a node: the bus name and the object.
    fn link(&self, key: u64) -> Value {
        let name = self.bus.as_ref().map_or("", |b| &b.name);
        Struct(vec![text(name), Path(path(key))])
    }

    fn event(&mut self, key: u64, [class, member, detail]: [&str; 3], n: [i32; 2], value: Value) {
        let body = [
            text(detail),
            Int(n[0]),
            Int(n[1]),
            any(value),
            Array("{sv}", vec![]),
        ];
        let class = format!("org.a11y.atspi.Event.{class}");
        if let Some(bus) = &mut self.bus {
            bus.signal(&path(key), &class, member, &body);
        }
    }

    fn state(&mut self, key: u64, name: &str, on: bool) {
        let what = ["Object", "StateChanged", name];
        self.event(key, what, [on as i32, 0], Int(0));
    }

    fn tell_active(&mut self) {
        let member = if self.active {
            "Activate"
        } else {
            "Deactivate"
        };
        self.event(1, ["Window", member, ""], [0, 0], text(NAME));
        self.state(1, "active", self.active);
        if self.active && self.shown.focus != 0 {
            self.state(self.shown.focus, "focused", true);
        }
    }

    fn property(&self, i: usize, name: &str) -> Option<Value> {
        let node = &self.shown.nodes[i];
        let typed = node.typed.as_ref();
        Some(match name {
            "Name" => text(&*node.name),
            "Description" | "HelpText" | "Locale" | "AccessibleId" => text(""),
            "Parent" => match i {
                0 => self.parent.clone(),
                1 => self.link(0),
                _ => self.link(1),
            },
            "ChildCount" => Int(self.children(i).len() as i32),
            "ToolkitName" => text(NAME),
            "Version" => text(env!("CARGO_PKG_VERSION")),
            "AtspiVersion" => text("2.1"),
            "Id" => Int(self.number),
            "NActions" => Int((node.id != 0) as i32),
            "CharacterCount" => Int(typed?.0.chars().count() as i32),
            "CaretOffset" => Int(typed?.1),
            _ => return None,
        })
    }

    fn children(&self, i: usize) -> &[Node] {
        match i {
            0 => &self.shown.nodes[1..2],
            1 => &self.shown.nodes[2..],
            _ => &[],
        }
    }

    fn links(&self, nodes: &[Node]) -> Vec<Value> {
        nodes.iter().map(|n| self.link(n.key)).collect()
    }

    fn states(&self, node: &Node) -> Vec<Value> {
        // Enabled, sensitive, showing and visible.
        let mut bits = 1u64 << 8 | 1 << 24 | 1 << 25 | 1 << 30;
        if node.role == FRAME && self.active {
            bits |= 1 << ACTIVE;
        }
        if node.id != 0 {
            bits |= 1 << 11; // can have the focus
        }
        if node.role == ENTRY {
            bits |= 1 << 7; // can be written to
        }
        if node.key == self.shown.focus && self.active {
            bits |= 1 << FOCUSED;
        }
        vec![Uint(bits as u32), Uint((bits >> 32) as u32)]
    }

    /// Moves screen coordinates (`kind` 0) to the window's.
    fn origin(&self, kind: i32) -> (i32, i32) {
        if kind == 0 { self.shown.origin } else { (0, 0) }
    }

    /// The answer to a call, `None` for what is not known here.
    fn reply(&mut self, call: &Message, tell: &dyn Fn(Wish)) -> Option<Vec<Value>> {
        let interface = call.interface.strip_prefix("org.a11y.atspi.");
        let interface = interface.unwrap_or(&call.interface);
        if call.path == "/org/a11y/atspi/cache" {
            let none = Array("((so)(so)(so)iiassusau)", vec![]);
            return (call.member == "GetItems").then(|| vec![none]);
        }
        let key = call.path.strip_prefix(ROOT)?;
        let key = if key == "root" { 0 } else { key.parse().ok()? };
        let i = self.shown.nodes.iter().position(|n| n.key == key)?;
        let node = &self.shown.nodes[i];
        let [x, y, w, h] = node.area;
        let one = |v: Value| Some(vec![v]);
        match (interface, &*call.member) {
            (PROPERTIES, "Get") => one(any(self.property(i, call.text(1))?)),
            (PROPERTIES, "GetAll") => {
                let names: &[&str] = match call.text(0).rsplit('.').next()? {
                    "Accessible" => &["Name", "Description", "Parent", "ChildCount"],
                    "Application" => &["ToolkitName", "Version", "AtspiVersion", "Id"],
                    "Action" => &["NActions"],
                    "Text" => &["CharacterCount", "CaretOffset"],
                    _ => &[],
                };
                let one = |n: &&str| Some(Struct(vec![text(*n), any(self.property(i, n)?)]));
                Some(vec![Array("{sv}", names.iter().filter_map(one).collect())])
            }
            (PROPERTIES, "Set") => {
                if let (0, "Id", Some(Any(v))) = (i, call.text(1), call.body.get(2)) {
                    self.number = if let Int(v) = **v { v } else { 0 };
                }
                Some(vec![])
            }
            ("Accessible", "GetChildAtIndex") => {
                let child = self.children(i).get(call.int(0) as usize);
                one(child.map_or_else(nowhere, |c| self.link(c.key)))
            }
            ("Accessible", "GetChildren") => one(Array("(so)", self.links(self.children(i)))),
            ("Accessible", "GetIndexInParent") => one(Int(i.saturating_sub(2) as i32)),
            ("Accessible", "GetRelationSet") => one(Array("(ua(so))", vec![])),
            ("Accessible", "GetRole") => one(Uint(node.role)),
            ("Accessible", "GetRoleName" | "GetLocalizedRoleName") => one(text(match node.role {
                APPLICATION => "application",
                FRAME => "frame",
                BUTTON => "button",
                ENTRY => "entry",
                _ => "label",
            })),
            ("Accessible", "GetState") => one(Array("u", self.states(node))),
            ("Accessible", "GetAttributes") => one(Array("{ss}", vec![])),
            ("Accessible", "GetApplication") => one(self.link(0)),
            ("Accessible", "GetInterfaces") => {
                let mut all = vec!["Accessible"];
                all.push(if i == 0 { "Application" } else { "Component" });
                all.extend((node.id != 0).then_some("Action"));
                all.extend(node.typed.as_ref().map(|_| "Text"));
                let all = all.iter().map(|n| text(format!("org.a11y.atspi.{n}")));
                one(Array("s", all.collect()))
            }
            ("Application", "GetLocale") => one(text("C")),
            ("Component", member) if i > 0 => {
                let from = self.origin(call.int(if member.contains("Point") { 2 } else { 0 }));
                let at = (call.int(0) - from.0, call.int(1) - from.1);
                let has = |n: &&Node| {
                    let [x, y, w, h] = n.area;
                    (x..x + w).contains(&at.0) && (y..y + h).contains(&at.1)
                };
                match member {
                    "GetExtents" => {
                        let all = [x + from.0, y + from.1, w, h].map(Int);
                        one(Struct(all.to_vec()))
                    }
                    "GetPosition" => Some(vec![Int(x + from.0), Int(y + from.1)]),
                    "Contains" => one(Bool(has(&node))),
                    "GetSize" => Some(vec![Int(w), Int(h)]),
                    "GetAccessibleAtPoint" => {
                        let small = |n: &&Node| n.area[2] as i64 * n.area[3] as i64;
                        let found = self.shown.nodes[2..].iter().filter(has).min_by_key(small);
                        one(self.link(found.map_or(1, |n| n.key)))
                    }
                    "GetLayer" => one(Uint(if node.role == FRAME { 7 } else { 3 })),
                    "GrabFocus" => {
                        if node.id != 0 {
                            tell(Wish::Focus(node.id));
                        }
                        one(Bool(node.id != 0))
                    }
                    _ => None,
                }
            }
            ("Action", member) if node.id != 0 => match member {
                "GetName" | "GetLocalizedName" => one(text("click")),
                "GetDescription" | "GetKeyBinding" => one(text("")),
                "GetActions" => {
                    let click = Struct(vec![text("click"), text(""), text("")]);
                    one(Array("(sss)", vec![click]))
                }
                "DoAction" => {
                    tell(Wish::Press(node.id));
                    one(Bool(true))
                }
                _ => None,
            },
            ("Text", member) => {
                let letters: Vec<char> = node.typed.as_ref()?.0.chars().collect();
                let count = letters.len() as i32;
                let part = |from: i32, to: i32| {
                    let to = if to < 0 { count } else { to.min(count) };
                    let from = from.clamp(0, to);
                    let some = &letters[from as usize..to as usize];
                    (some.iter().collect::<String>(), from, to)
                };
                let at = call.int(0);
                match member {
                    "GetText" => one(text(part(at, call.int(1)).0)),
                    "GetCharacterAtOffset" => {
                        one(Int(letters.get(at as usize).map_or(0, |c| *c as i32)))
                    }
                    // Letters one by one, or all there is.
                    "GetStringAtOffset" | "GetTextAtOffset" => {
                        let (some, from, to) = match call.int(1) {
                            0 => part(at, at + 1),
                            _ => part(0, count),
                        };
                        Some(vec![text(some), Int(from), Int(to)])
                    }
                    "GetNSelections" => one(Int(0)),
                    "GetSelection" => Some(vec![Int(0), Int(0)]),
                    "GetCharacterExtents" => Some([x, y, w, h].map(Int).to_vec()),
                    "GetDefaultAttributes" => one(Array("{ss}", vec![])),
                    "GetAttributes" | "GetAttributeRun" => {
                        Some(vec![Array("{ss}", vec![]), Int(0), Int(count)])
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// Follows whether a screen reader runs.
fn watch(session: &str, wanted: impl Fn(bool)) -> std::io::Result<()> {
    let mut bus = Bus::connect(session)?;
    bus.hear(&format!("path='{PLACE}',interface='{PROPERTIES}'"))?;
    // Whoever keeps the status can come and go.
    bus.follow(A11Y)?;
    let mut on = false;
    loop {
        let status = [A11Y, PLACE, PROPERTIES, "GetAll"];
        let status = bus.ask(status, &[text("org.a11y.Status")]);
        let yes = |v: &Value| matches!(v, Struct(p) if p.last() == Some(&any(Bool(true))));
        let body = status.map(|s| s.body).unwrap_or_default();
        let now = matches!(body.first(), Some(Array(_, all)) if all.iter().any(yes));
        if now != std::mem::replace(&mut on, now) {
            wanted(now);
        }
        bus.patient()?;
        bus.next()?;
    }
}

/// Joins the bus of the screen readers and hears what is said there.
fn listen(session: &str, turn: u32, news: &Sender<News>) -> std::io::Result<()> {
    let place = Bus::connect(session)?.ask([A11Y, PLACE, A11Y, "GetAddress"], &[])?;
    let mut bus = Bus::connect(place.text(0))?;
    bus.follow(REGISTRY)?;
    bus.patient()?;
    let _ = news.send(News::Joined(turn, bus.other()?));
    loop {
        let message = bus.next()?;
        if message.member == "NameOwnerChanged" && !message.text(1).is_empty() {
            // The program that keeps all apps is gone: another must be told.
            return Ok(());
        }
        let (done, wait) = sync_channel(0);
        let _ = news.send(News::Heard(turn, message, done));
        let _ = wait.recv();
    }
}

impl State {
    /// The only place that writes to the bus, which can take its time.
    fn run(
        mut self,
        session: String,
        hear: Receiver<News>,
        news: Sender<News>,
        tell: impl Fn(Wish),
    ) {
        // After a while when there was a connection before.
        let join = |turn: u32, wait: u64| {
            let (session, news) = (session.clone(), news.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(wait));
                let _ = listen(&session, turn, &news);
                let _ = news.send(News::Gone(turn));
            });
        };
        for one in hear {
            match one {
                News::Wanted(on) => {
                    self.wanted = on;
                    self.leave();
                    if on {
                        join(self.turn, 0);
                    }
                }
                News::Gone(turn) if turn == self.turn => {
                    self.leave();
                    if self.wanted {
                        join(self.turn, 2);
                    }
                }
                News::Joined(turn, mut bus) if turn == self.turn => {
                    let root = "/org/a11y/atspi/accessible/root";
                    let socket = "org.a11y.atspi.Socket";
                    let embed = [REGISTRY, root, socket, "Embed"];
                    let mine = Struct(vec![text(&*bus.name), Path(path(0))]);
                    if bus.call(embed, 0, &[mine]).is_err() {
                        bus.close();
                    }
                    self.bus = Some(bus);
                }
                News::Joined(_, bus) => bus.close(),
                News::Heard(turn, message, _done) if turn == self.turn => {
                    self.heard(&message, &tell);
                }
                News::Gone(_) | News::Heard(..) => {}
                News::Active(on) => {
                    self.active = on;
                    self.tell_active();
                }
                News::Show(shown) => self.show(shown),
            }
        }
    }

    fn leave(&mut self) {
        if let Some(bus) = self.bus.take() {
            bus.close();
        }
        self.turn += 1;
        (self.parent, self.number) = (nowhere(), 0);
    }

    fn heard(&mut self, message: &Message, tell: &dyn Fn(Wish)) {
        if message.kind == CALL {
            let reply = self.reply(message, tell);
            if let Some(bus) = &mut self.bus
                && bus.answer(message, reply).is_err()
            {
                bus.close();
            }
        } else if let Some(Struct(parent)) = message.body.first()
            && let [Text(name), Text(at)] = &parent[..]
        {
            // The answer to `Embed`: now everybody knows the app.
            self.parent = Struct(vec![text(&**name), Path(at.clone())]);
            self.tell_active();
        }
    }

    /// Tells what of the things on screen is new.
    fn show(&mut self, new: Shown) {
        let old = std::mem::replace(&mut self.shown, new);
        if self.bus.is_none() {
            return;
        }
        let new = self.shown.nodes.clone();
        for (some, other, what) in [(&old.nodes, &new, "remove"), (&new, &old.nodes, "add")] {
            for (i, node) in some.iter().enumerate().skip(2) {
                if !other.iter().any(|o| o.key == node.key) {
                    let link = self.link(node.key);
                    let what = ["Object", "ChildrenChanged", what];
                    self.event(1, what, [i as i32 - 2, 0], link);
                }
            }
        }
        let (before, focus) = (old.focus, self.shown.focus);
        if before != focus {
            if new.iter().any(|n| n.key == before) {
                self.state(before, "focused", false);
            }
            if self.active {
                self.state(focus, "focused", true);
            }
        } else if let Some(now) = new.iter().find(|n| n.key == focus)
            && let Some(was) = old.nodes.iter().find(|n| n.key == focus)
            && let (Some(was), Some(now)) = (&was.typed, &now.typed)
            && was != now
        {
            self.typed(focus, was, now);
        }
        if let Some(said) = self.shown.toast.clone()
            && old.toast.as_ref() != Some(&said)
        {
            self.event(1, ["Object", "Announcement", ""], [1, 0], text(said));
        }
    }
}

impl Voice {
    /// Watches for screen readers; `tell` hears what they want.
    pub fn start(tell: impl Fn(Wish) + Send + Clone + 'static) -> Voice {
        let session = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_else(|_| {
            let folder = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
            format!("unix:path={folder}/bus")
        });
        let state = State {
            bus: None,
            wanted: false,
            turn: 0,
            parent: nowhere(),
            number: 0,
            active: false,
            shown: Shown {
                nodes: vec![node(0, APPLICATION), node(1, FRAME)],
                focus: 0,
                origin: (0, 0),
                toast: None,
            },
        };
        let (news, hear) = channel();
        let (place, tells, to) = (session.clone(), tell.clone(), news.clone());
        std::thread::spawn(move || state.run(place, hear, to, tells));
        let to = news.clone();
        std::thread::spawn(move || {
            let wanted = |on| {
                let _ = to.send(News::Wanted(on));
                tell(Wish::Listen(on));
            };
            let _ = watch(&session, wanted);
            wanted(false);
        });
        Voice(news)
    }

    pub fn active(&self, on: bool) {
        let _ = self.0.send(News::Active(on));
    }

    /// Tells what is on screen now.
    pub fn show(&self, ui: &Ui, origin: (i32, i32)) {
        let scale = ui.canvas.scale;
        let pixels = |r: Rect| [r.x, r.y, r.w, r.h].map(|v| (v * scale).round() as i32);
        let mut nodes = vec![node(0, APPLICATION), node(1, FRAME)];
        nodes[1].area = pixels(ui.window());
        let (focus, mut focused) = (ui.reading(), 1);
        for e in ui.elements() {
            let role = match (e.id, e.sense & WRITE) {
                (0, _) => LABEL,
                (_, WRITE) => ENTRY,
                _ if e.sense & PLAIN != 0 => LABEL,
                _ => BUTTON,
            };
            let mut node = Node {
                id: e.id,
                area: pixels(e.rect),
                name: e.text,
                ..node(0, role)
            };
            if let Some((typed, cursor)) = ui.typed.as_ref().filter(|_| focus == Some(e.id))
                && role == ENTRY
            {
                let before = typed[..*cursor].chars().count() as i32;
                let name = node.name.strip_suffix(&**typed).unwrap_or(&node.name);
                node.name = name.trim_end_matches(", ").into();
                node.typed = Some((typed.clone(), before));
            }
            let mut hasher = DefaultHasher::new();
            (e.id, role, &node.name, node.typed.is_some()).hash(&mut hasher);
            node.key = hasher.finish() | 1 << 63;
            while nodes.iter().any(|n| n.key == node.key) {
                node.key += 1;
            }
            if e.id != 0 && focus == Some(e.id) {
                focused = node.key;
            }
            nodes.push(node);
        }
        if focus.is_none() && ui.is_covered() && nodes.len() > 2 {
            // The title of what has opened.
            focused = nodes[2].key;
        }
        let _ = self.0.send(News::Show(Shown {
            nodes,
            focus: focused,
            origin,
            toast: ui.toasted().map(str::to_string),
        }));
    }
}

impl State {
    /// Tells how the text in a field changed.
    fn typed(&mut self, key: u64, was: &(String, i32), now: &(String, i32)) {
        let old: Vec<char> = was.0.chars().collect();
        let new: Vec<char> = now.0.chars().collect();
        let same = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let (old, new) = (&old[same..], &new[same..]);
        let after = old.iter().rev().zip(new.iter().rev());
        let after = after.take_while(|(a, b)| a == b).count();
        for (what, some) in [("delete", old), ("insert", new)] {
            let some = &some[..some.len() - after];
            if !some.is_empty() {
                let what = ["Object", "TextChanged", what];
                let size = [same as i32, some.len() as i32];
                self.event(key, what, size, text(some.iter().collect::<String>()));
            }
        }
        if was.1 != now.1 {
            let what = ["Object", "TextCaretMoved", ""];
            self.event(key, what, [now.1, 0], Int(0));
        }
    }
}
