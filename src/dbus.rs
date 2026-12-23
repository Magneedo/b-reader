//! As much of D-Bus as a screen reader needs: messages over a socket.

use std::io::{Error, ErrorKind, Read, Result, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{SocketAddr, UnixStream};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Byte(u8),
    Bool(bool),
    Int(i32),
    Uint(u32),
    Text(String),
    Path(String),
    Sign(String),
    Struct(Vec<Value>),
    /// The type of its items, and those.
    Array(&'static str, Vec<Value>),
    Any(Box<Value>),
}

use Value::*;

pub fn text(s: impl Into<String>) -> Value {
    Text(s.into())
}

pub fn any(v: Value) -> Value {
    Any(Box::new(v))
}

fn signature(values: &[Value]) -> String {
    let one = |v: &Value| match v {
        Byte(_) => "y".into(),
        Bool(_) => "b".into(),
        Int(_) => "i".into(),
        Uint(_) => "u".into(),
        Text(_) => "s".into(),
        Path(_) => "o".into(),
        Sign(_) => "g".into(),
        Struct(all) => format!("({})", signature(all)),
        Array(of, _) => format!("a{of}"),
        Any(_) => "v".into(),
    };
    values.iter().map(one).collect()
}

fn pad(out: &mut Vec<u8>, to: usize) {
    out.resize(out.len().next_multiple_of(to), 0);
}

/// Where values of a type start.
fn step(kind: char) -> usize {
    match kind {
        'y' | 'g' | 'v' => 1,
        'n' | 'q' => 2,
        '(' | '{' | 'x' | 't' | 'd' => 8,
        _ => 4,
    }
}

fn write(value: &Value, out: &mut Vec<u8>) {
    let number = |out: &mut Vec<u8>, v: u32| {
        pad(out, 4);
        out.extend(v.to_le_bytes());
    };
    match value {
        Byte(v) => out.push(*v),
        Bool(v) => number(out, *v as u32),
        Int(v) => number(out, *v as u32),
        Uint(v) => number(out, *v),
        Text(s) | Path(s) => {
            number(out, s.len() as u32);
            out.extend(s.bytes().chain([0]));
        }
        Sign(s) => {
            out.push(s.len() as u8);
            out.extend(s.bytes().chain([0]));
        }
        Struct(all) => {
            pad(out, 8);
            all.iter().for_each(|v| write(v, out));
        }
        Array(of, all) => {
            number(out, 0);
            let at = out.len() - 4;
            pad(out, step(of.chars().next().unwrap_or('y')));
            let from = out.len();
            all.iter().for_each(|v| write(v, out));
            let size = (out.len() - from) as u32;
            out[at..at + 4].copy_from_slice(&size.to_le_bytes());
        }
        Any(v) => {
            write(&Sign(signature(std::slice::from_ref(v))), out);
            write(v, out);
        }
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, count: usize, step: usize) -> Option<&[u8]> {
        let from = self.at.next_multiple_of(step);
        self.at = from.checked_add(count)?;
        self.bytes.get(from..self.at)
    }

    fn number(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4, 4)?.try_into().ok()?))
    }

    fn text(&mut self, size: usize) -> Option<String> {
        let text = String::from_utf8(self.take(size, 1)?.to_vec()).ok()?;
        self.take(1, 1)?;
        Some(text)
    }

    /// Reads a value of the type `sign` starts with, and takes that off.
    fn read(&mut self, sign: &mut &str, deep: usize) -> Option<Value> {
        let kind = sign.chars().next().filter(|_| deep < 16)?;
        *sign = &sign[kind.len_utf8()..];
        Some(match kind {
            'y' => Byte(self.take(1, 1)?[0]),
            'b' => Bool(self.number()? != 0),
            'i' => Int(self.number()? as i32),
            'u' => Uint(self.number()?),
            's' | 'o' => {
                let size = self.number()? as usize;
                Text(self.text(size)?)
            }
            'g' => {
                let size = self.take(1, 1)?[0] as usize;
                Sign(self.text(size)?)
            }
            'v' => {
                let Some(Sign(inner)) = self.read(&mut "g", deep) else {
                    return None;
                };
                any(self.read(&mut &*inner, deep + 1)?)
            }
            '(' | '{' => {
                self.take(0, 8)?;
                let mut all = vec![];
                while !sign.starts_with([')', '}']) {
                    all.push(self.read(sign, deep + 1)?);
                }
                *sign = &sign[1..];
                // An empty one would let an array of them go on for ever.
                Struct(Some(all).filter(|a| !a.is_empty())?)
            }
            'a' => {
                let size = self.number()? as usize;
                self.take(0, step(sign.chars().next()?))?;
                let end = self.at.checked_add(size)?;
                let of = *sign;
                *sign = &of[one(of)?..];
                let mut all = vec![];
                while self.at < end {
                    all.push(self.read(&mut { of }, deep + 1)?);
                }
                Array("", all)
            }
            _ => return None,
        })
    }
}

/// How long the first type of a signature is.
fn one(sign: &str) -> Option<usize> {
    let mut open = 0;
    for (i, c) in sign.char_indices() {
        match c {
            '(' | '{' => open += 1,
            ')' | '}' => open -= 1,
            'a' => continue,
            _ => {}
        }
        if open == 0 {
            return Some(i + 1);
        }
    }
    None
}

pub const CALL: u8 = 1;
const ANSWER: u8 = 2;
const ERROR: u8 = 3;
const SIGNAL: u8 = 4;

#[derive(Default, Debug)]
pub struct Message {
    pub kind: u8,
    pub serial: u32,
    pub path: String,
    pub interface: String,
    pub member: String,
    pub sender: String,
    /// The call this answers.
    to: u32,
    pub body: Vec<Value>,
}

impl Message {
    /// The number or text at a place in the body.
    pub fn int(&self, i: usize) -> i32 {
        match self.body.get(i) {
            Some(Int(v)) => *v,
            Some(Uint(v)) => *v as i32,
            _ => 0,
        }
    }

    pub fn text(&self, i: usize) -> &str {
        match self.body.get(i) {
            Some(Text(s)) => s,
            _ => "",
        }
    }
}

/// Where a call goes: to whom, the object, the interface and the method.
pub type Goal<'a> = [&'a str; 4];

const DAEMON: &str = "org.freedesktop.DBus";

pub struct Bus {
    stream: UnixStream,
    serial: u32,
    /// Its own name there.
    pub name: String,
}

impl Bus {
    pub fn connect(address: &str) -> Result<Bus> {
        let mut failed = Error::from(ErrorKind::Unsupported);
        for one in address.split(';') {
            let parts = one.strip_prefix("unix:").unwrap_or_default().split(',');
            let mut to = parts.filter_map(|part| match part.split_once('=')? {
                ("path", path) => Some(SocketAddr::from_pathname(path)),
                ("abstract", name) => Some(SocketAddr::from_abstract_name(name)),
                _ => None,
            });
            let Some(to) = to.next() else { continue };
            match to.and_then(|to| UnixStream::connect_addr(&to)) {
                Ok(stream) => return Bus::greet(stream),
                Err(e) => failed = e,
            }
        }
        Err(failed)
    }

    fn greet(mut stream: UnixStream) -> Result<Bus> {
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(1)))?;
        let user = std::fs::metadata("/proc/self")?.uid().to_string();
        let user: String = user.bytes().map(|b| format!("{b:02x}")).collect();
        stream.write_all(format!("\0AUTH EXTERNAL {user}\r\n").as_bytes())?;
        let mut answer = vec![];
        while !answer.ends_with(b"\r\n") && answer.len() < 1000 {
            let mut byte = [0];
            stream.read_exact(&mut byte)?;
            answer.extend(byte);
        }
        if !answer.starts_with(b"OK ") {
            return Err(ErrorKind::PermissionDenied.into());
        }
        stream.write_all(b"BEGIN\r\n")?;
        let mut bus = Bus {
            stream,
            serial: 0,
            name: String::new(),
        };
        let hello = [DAEMON, "/org/freedesktop/DBus", DAEMON, "Hello"];
        bus.name = bus.ask(hello, &[])?.text(0).into();
        Ok(bus)
    }

    /// A second handle, to write from another thread.
    pub fn other(&self) -> Result<Bus> {
        Ok(Bus {
            stream: self.stream.try_clone()?,
            serial: 1 << 30,
            name: self.name.clone(),
        })
    }

    /// Hears from now on when a name there is taken or given up.
    pub fn follow(&mut self, name: &str) -> Result<()> {
        self.hear(&format!(
            "sender='{DAEMON}',member='NameOwnerChanged',arg0='{name}'"
        ))
    }

    /// Hears the signals that fit a rule from now on.
    pub fn hear(&mut self, rule: &str) -> Result<()> {
        let add = [DAEMON, "/org/freedesktop/DBus", DAEMON, "AddMatch"];
        self.ask(add, &[text(format!("type='signal',{rule}"))])?;
        Ok(())
    }

    /// Waits for messages as long as it takes from now on.
    pub fn patient(&self) -> Result<()> {
        self.stream.set_read_timeout(None)
    }

    pub fn close(&self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    fn send(
        &mut self,
        [kind, flags]: [u8; 2],
        fields: &[(u8, Value)],
        body: &[Value],
    ) -> Result<u32> {
        self.serial += 1;
        let mut content = vec![];
        body.iter().for_each(|v| write(v, &mut content));
        let sign = (8, Sign(signature(body)));
        let fields = fields.iter().chain([&sign]);
        let fields = fields.map(|(code, v)| Struct(vec![Byte(*code), any(v.clone())]));
        let mut out = vec![b'l', kind, flags, 1];
        write(&Uint(content.len() as u32), &mut out);
        write(&Uint(self.serial), &mut out);
        write(&Array("(yv)", fields.collect()), &mut out);
        pad(&mut out, 8);
        out.append(&mut content);
        self.stream.write_all(&out)?;
        Ok(self.serial)
    }

    pub fn call(&mut self, goal: Goal, flags: u8, body: &[Value]) -> Result<u32> {
        let [to, path, interface, member] = goal;
        let fields = [
            (1, Path(path.into())),
            (2, text(interface)),
            (3, text(member)),
            (6, text(to)),
        ];
        self.send([CALL, flags], &fields, body)
    }

    pub fn signal(&mut self, path: &str, interface: &str, member: &str, body: &[Value]) {
        let fields = [
            (1, Path(path.into())),
            (2, text(interface)),
            (3, text(member)),
        ];
        // Whoever reads finds out that the bus is gone.
        if self.send([SIGNAL, 0], &fields, body).is_err() {
            self.close();
        }
    }

    /// Answers a call; one nobody here knows gets an error.
    pub fn answer(&mut self, call: &Message, body: Option<Vec<Value>>) -> Result<u32> {
        let mut fields = vec![(5, Uint(call.serial)), (6, text(&*call.sender))];
        match body {
            Some(body) => self.send([ANSWER, 0], &fields, &body),
            None => {
                fields.push((4, text("org.freedesktop.DBus.Error.UnknownMethod")));
                self.send([ERROR, 0], &fields, &[text("not known here")])
            }
        }
    }

    pub fn next(&mut self) -> Result<Message> {
        let broken = || Error::from(ErrorKind::InvalidData);
        let mut head = vec![0; 16];
        self.stream.read_exact(&mut head)?;
        let word = |at: usize| u32::from_le_bytes([0, 1, 2, 3].map(|i| head[at + i]));
        let (size, serial, fields) = (word(4) as usize, word(8), word(12) as usize);
        if head[0] != b'l' || size.max(fields) > 1 << 24 {
            return Err(broken());
        }
        let mut message = Message {
            kind: head[1],
            serial,
            ..Default::default()
        };
        let start = (16 + fields).next_multiple_of(8);
        head.resize(start, 0);
        self.stream.read_exact(&mut head[16..])?;
        let mut body = vec![0; size];
        self.stream.read_exact(&mut body)?;
        let mut reader = Reader {
            bytes: &head[..16 + fields],
            at: 12,
        };
        let Some(Array(_, all)) = reader.read(&mut "a(yv)", 0) else {
            return Err(broken());
        };
        let mut sign = String::new();
        for field in all {
            let Struct(field) = field else { continue };
            let [Byte(code), Any(value)] = &field[..] else {
                continue;
            };
            match (code, &**value) {
                (1, Text(s)) => message.path = s.clone(),
                (2, Text(s)) => message.interface = s.clone(),
                (3, Text(s)) => message.member = s.clone(),
                (5, Uint(v)) => message.to = *v,
                (7, Text(s)) => message.sender = s.clone(),
                (8, Sign(s)) => sign = s.clone(),
                _ => {}
            }
        }
        let (mut reader, mut sign) = (
            Reader {
                bytes: &body,
                at: 0,
            },
            &*sign,
        );
        while let Some(value) = reader.read(&mut sign, 0) {
            message.body.push(value);
        }
        Ok(message)
    }

    /// Calls somebody who is there already and waits for the answer; what else
    /// comes meanwhile is dropped.
    pub fn ask(&mut self, goal: Goal, body: &[Value]) -> Result<Message> {
        const NO_START: u8 = 2;
        let serial = self.call(goal, NO_START, body)?;
        loop {
            let message = self.next()?;
            match message.kind {
                ANSWER if message.to == serial => return Ok(message),
                ERROR if message.to == serial => return Err(ErrorKind::NotFound.into()),
                _ => {}
            }
        }
    }
}
