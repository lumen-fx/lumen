//! Speech Dispatcher, the speech service of Linux and BSD desktops, spoken to
//! over its own socket in SSIP, its text protocol.
//!
//! No client library: the protocol is a few lines of text each way, and
//! speaking it here keeps the module free of a system library to build or
//! load against. The socket is the one `SPEECHD_ADDRESS` names
//! (`unix_socket:<path>`), else the per-user one under `XDG_RUNTIME_DIR`.
//! When no service answers there, the module starts one the way Speech
//! Dispatcher's own clients do, with `speech-dispatcher --spawn`, and waits
//! for its socket.
//!
//! Speech Dispatcher reports the end of a message asynchronously on the same
//! socket. A reader thread sorts those reports from the replies to commands,
//! so [`Synth::busy`] is a look at a flag rather than a round trip.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::backend::{Synth, Utterance, VoiceInfo};

/// How long a command may take to answer.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a service the module started may take to open its socket.
const SPAWN_TIMEOUT: Duration = Duration::from_secs(3);

/// The program that starts the service.
const SPAWN_PROGRAM: &str = "speech-dispatcher";

/// Connect to the user's Speech Dispatcher, starting it if it is not
/// running.
pub(crate) fn open() -> Result<Box<dyn Synth>, String> {
    let path = socket_path(
        std::env::var("SPEECHD_ADDRESS").ok(),
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
    )?;
    let stream = connect_or_spawn(&path, SPAWN_PROGRAM)?;
    Ok(Box::new(Ssip::connect(stream)?))
}

/// Where the service listens.
fn socket_path(
    address: Option<String>,
    runtime_dir: Option<PathBuf>,
    home: Option<PathBuf>,
) -> Result<PathBuf, String> {
    if let Some(address) = address.filter(|a| !a.is_empty()) {
        return match address.strip_prefix("unix_socket:") {
            Some(path) => Ok(PathBuf::from(path)),
            None => Err(format!(
                "SPEECHD_ADDRESS is `{address}`; only a `unix_socket:` address is supported"
            )),
        };
    }
    match (runtime_dir, home) {
        (Some(dir), _) => Ok(dir.join("speech-dispatcher").join("speechd.sock")),
        (None, Some(home)) => Ok(home
            .join(".cache")
            .join("speech-dispatcher")
            .join("speechd.sock")),
        (None, None) => Err(
            "neither XDG_RUNTIME_DIR nor HOME is set, so there is no Speech \
                             Dispatcher socket to find"
                .to_string(),
        ),
    }
}

/// Connect to `path`, starting the service with `program` when nothing
/// listens there.
fn connect_or_spawn(path: &Path, program: &str) -> Result<UnixStream, String> {
    if let Ok(stream) = UnixStream::connect(path) {
        return Ok(stream);
    }
    let started = Command::new(program)
        .arg("--spawn")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match started {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!(
                "Speech Dispatcher is not running and is not installed (no `{program}` \
                 program); install the speech-dispatcher package"
            ));
        }
        Err(e) => return Err(format!("Speech Dispatcher did not start: {e}")),
        Ok(_) => {}
    }
    let deadline = Instant::now() + SPAWN_TIMEOUT;
    loop {
        match UnixStream::connect(path) {
            Ok(stream) => return Ok(stream),
            Err(e) if Instant::now() >= deadline => {
                return Err(format!(
                    "Speech Dispatcher did not open {}: {e}",
                    path.display()
                ));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// One reply: its code and every line of text, the last one included.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Reply {
    code: u16,
    lines: Vec<String>,
}

impl Reply {
    fn last(&self) -> &str {
        self.lines.last().map_or("", String::as_str)
    }
}

/// What the reader thread learned from the service's own reports.
#[derive(Default)]
struct Heard {
    /// Messages the service finished or cancelled.
    over: HashSet<u64>,
    /// The connection closed.
    closed: bool,
}

/// A connection to Speech Dispatcher.
pub(crate) struct Ssip {
    stream: UnixStream,
    replies: Receiver<Reply>,
    heard: Arc<Mutex<Heard>>,
    /// The message being spoken, by the service's id for it.
    current: Option<u64>,
    /// Whether the last utterance named a voice, which then has to be
    /// unset for one that names none.
    voice_set: bool,
}

impl Ssip {
    /// Speak SSIP over `stream`: name the client and ask for end reports.
    pub(crate) fn connect(stream: UnixStream) -> Result<Self, String> {
        let reading = stream
            .try_clone()
            .map_err(|e| format!("the Speech Dispatcher socket: {e}"))?;
        let (tx, replies) = channel();
        let heard = Arc::new(Mutex::new(Heard::default()));
        let shared = Arc::clone(&heard);
        std::thread::Builder::new()
            .name("lumen-speech-ssip".to_string())
            .spawn(move || read(reading, &tx, &shared))
            .map_err(|e| format!("the Speech Dispatcher reader thread: {e}"))?;
        let mut ssip = Self {
            stream,
            replies,
            heard,
            current: None,
            voice_set: false,
        };
        let user = std::env::var("USER")
            .ok()
            .filter(|u| !u.is_empty() && u.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or_else(|| "user".to_string());
        ssip.command(&format!("SET self CLIENT_NAME {user}:lumen:speech"))?;
        ssip.command("SET self NOTIFICATION END on")?;
        ssip.command("SET self NOTIFICATION CANCEL on")?;
        Ok(ssip)
    }

    /// Send one line and wait for its reply; a reply outside 2xx is an
    /// error carrying the service's words.
    fn command(&mut self, line: &str) -> Result<Reply, String> {
        self.send_raw(&format!("{line}\r\n"))?;
        let reply = self.reply(line)?;
        if (200..300).contains(&reply.code) {
            Ok(reply)
        } else {
            Err(format!(
                "Speech Dispatcher refused `{line}`: {} {}",
                reply.code,
                reply.last()
            ))
        }
    }

    fn send_raw(&mut self, text: &str) -> Result<(), String> {
        self.stream
            .write_all(text.as_bytes())
            .map_err(|e| format!("Speech Dispatcher: {e}"))
    }

    fn reply(&self, line: &str) -> Result<Reply, String> {
        self.replies
            .recv_timeout(REPLY_TIMEOUT)
            .map_err(|_| format!("Speech Dispatcher did not answer `{line}`"))
    }
}

/// `text` as the data block of a `SPEAK`: CRLF lines, a line that starts
/// with a dot doubled, and the lone dot that ends it.
fn data_block(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.starts_with('.') {
            out.push('.');
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str(".\r\n");
    out
}

/// The SSIP settings for `utterance`: rate, pitch and volume each run from
/// -100 to 100 with 0 normal.
fn settings(utterance: &Utterance) -> [String; 3] {
    let scale = |v: f32| (v * 100.0).round().clamp(-100.0, 100.0) as i32;
    [
        format!("SET self RATE {}", scale(utterance.rate_log())),
        format!("SET self PITCH {}", scale(utterance.pitch - 1.0)),
        format!("SET self VOLUME {}", scale(utterance.volume * 2.0 - 1.0)),
    ]
}

impl Synth for Ssip {
    fn start(&mut self, utterance: &Utterance) -> Result<(), String> {
        // Only the message about to be queued is ever asked about, so the
        // ends heard so far are forgotten: over a long run the set would
        // otherwise keep one id for every message ever spoken.
        self.heard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .over
            .clear();
        for line in settings(utterance) {
            self.command(&line)?;
        }
        // A line break would end the command and start another, so a name
        // with a control character in it is no voice the service has, and
        // speaks in the default voice like any other unknown name.
        let voice = utterance
            .voice
            .as_ref()
            .filter(|v| !v.chars().any(char::is_control));
        match voice {
            Some(voice) => {
                // A name the service does not know leaves its default voice,
                // which is what the other platforms do too.
                if self
                    .command(&format!("SET self SYNTHESIS_VOICE {voice}"))
                    .is_ok()
                {
                    self.voice_set = true;
                }
            }
            None if self.voice_set => {
                // Setting a voice type drops the named voice.
                self.command("SET self VOICE_TYPE MALE1")?;
                self.voice_set = false;
            }
            None => {}
        }
        self.command("SPEAK")?;
        let block = data_block(&utterance.text);
        self.send_raw(&block)?;
        let queued = self.reply("SPEAK")?;
        if queued.code != 225 {
            return Err(format!(
                "Speech Dispatcher did not queue the text: {} {}",
                queued.code,
                queued.last()
            ));
        }
        let id = queued
            .lines
            .first()
            .and_then(|l| l.trim().parse::<u64>().ok())
            .ok_or_else(|| "Speech Dispatcher queued the text without an id".to_string())?;
        self.current = Some(id);
        Ok(())
    }

    fn busy(&mut self) -> bool {
        let heard = self.heard.lock().unwrap_or_else(|e| e.into_inner());
        !heard.closed && self.current.is_some_and(|id| !heard.over.contains(&id))
    }

    fn alive(&mut self) -> bool {
        !self.heard.lock().unwrap_or_else(|e| e.into_inner()).closed
    }

    fn cancel(&mut self) {
        let _ = self.command("CANCEL self");
        if let Some(id) = self.current.take() {
            self.heard
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .over
                .insert(id);
        }
    }

    fn voices(&mut self) -> Result<Vec<VoiceInfo>, String> {
        let reply = self.command("LIST SYNTHESIS_VOICES")?;
        let body = &reply.lines[..reply.lines.len().saturating_sub(1)];
        Ok(body
            .iter()
            .filter_map(|line| {
                let mut fields = line.split('\t');
                let name = fields.next()?.trim();
                if name.is_empty() {
                    return None;
                }
                let lang = fields.next().unwrap_or("").trim();
                Some(VoiceInfo {
                    id: name.to_string(),
                    name: name.to_string(),
                    lang: if lang == "none" {
                        String::new()
                    } else {
                        lang.to_string()
                    },
                })
            })
            .collect())
    }
}

impl Drop for Ssip {
    fn drop(&mut self) {
        let _ = self.send_raw("QUIT\r\n");
    }
}

/// The reader thread: sort the service's lines into replies to commands and
/// reports about messages, until the connection closes.
fn read(stream: UnixStream, replies: &Sender<Reply>, heard: &Mutex<Heard>) {
    let mut reader = BufReader::new(stream);
    let mut lines: Vec<String> = Vec::new();
    let mut raw = String::new();
    loop {
        raw.clear();
        match reader.read_line(&mut raw) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let line = raw.trim_end_matches(['\r', '\n']);
        let (Some(code), Some(sep)) = (
            line.get(..3).and_then(|c| c.parse::<u16>().ok()),
            line.as_bytes().get(3),
        ) else {
            continue;
        };
        lines.push(line.get(4..).unwrap_or("").to_string());
        if *sep == b'-' {
            continue;
        }
        let reply = Reply {
            code,
            lines: std::mem::take(&mut lines),
        };
        if (700..800).contains(&code) {
            // 702 END and 703 CANCELED close a message; the first line is
            // its id.
            if (code == 702 || code == 703)
                && let Some(id) = reply.lines.first().and_then(|l| l.trim().parse().ok())
            {
                heard
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .over
                    .insert(id);
            }
        } else if replies.send(reply).is_err() {
            break;
        }
    }
    heard.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    use super::*;

    fn utterance(text: &str) -> Utterance {
        Utterance {
            id: 1,
            text: text.to_string(),
            voice: None,
            rate: 1.0,
            pitch: 1.0,
            volume: 1.0,
        }
    }

    /// A Speech Dispatcher that answers like the real one and records what
    /// it was sent. `end` is sent `702 END` for message 7 when the test asks.
    struct Fake {
        sent: Arc<Mutex<String>>,
        end: Sender<()>,
    }

    fn fake() -> (Ssip, Fake) {
        let (client, server) = UnixStream::pair().expect("a socket pair");
        let sent = Arc::new(Mutex::new(String::new()));
        let (end, ended) = channel::<()>();
        let log = Arc::clone(&sent);
        std::thread::spawn(move || serve(server, &log, &ended));
        let ssip = Ssip::connect(client).expect("the handshake");
        (ssip, Fake { sent, end })
    }

    fn serve(stream: UnixStream, log: &Mutex<String>, ended: &Receiver<()>) {
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let mut in_data = false;
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            log.lock().unwrap().push_str(&line);
            let cmd = line.trim_end();
            let answer: String = if in_data {
                if cmd != "." {
                    continue;
                }
                in_data = false;
                "225-7\r\n225 OK MESSAGE QUEUED\r\n701-7\r\n701-1\r\n701 BEGIN\r\n".to_string()
            } else if cmd == "SPEAK" {
                in_data = true;
                "230 OK RECEIVING DATA\r\n".to_string()
            } else if cmd == "LIST SYNTHESIS_VOICES" {
                "249-Alice\ten-US\tnone\r\n249-Bob\tde\tnone\r\n249 OK VOICE LIST SENT\r\n"
                    .to_string()
            } else if cmd == "SET self SYNTHESIS_VOICE nobody" {
                "409 ERR NO SUCH VOICE\r\n".to_string()
            } else if cmd == "CANCEL self" {
                "210 OK CANCELED\r\n703-7\r\n703-1\r\n703 CANCELED\r\n".to_string()
            } else if cmd == "QUIT" {
                return;
            } else {
                "208 OK\r\n".to_string()
            };
            writer.write_all(answer.as_bytes()).unwrap();
            if answer.starts_with("225") {
                // Hold the end until the test asks for it.
                let writer = writer.try_clone().unwrap();
                let ended = ended.recv_timeout(Duration::from_millis(1));
                if ended.is_ok() {
                    let mut w = writer;
                    w.write_all(b"702-7\r\n702-1\r\n702 END\r\n").unwrap();
                }
            }
        }
    }

    fn wait_until(mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    }

    #[test]
    fn the_handshake_names_the_client_and_asks_for_end_reports() {
        let (ssip, fake) = fake();
        let sent = fake.sent.lock().unwrap().clone();
        assert!(sent.contains(":lumen:speech\r\n"), "{sent}");
        assert!(sent.contains("SET self NOTIFICATION END on\r\n"), "{sent}");
        assert!(
            sent.contains("SET self NOTIFICATION CANCEL on\r\n"),
            "{sent}"
        );
        drop(ssip);
    }

    #[test]
    fn an_utterance_is_busy_until_the_service_reports_its_end() {
        let (mut ssip, fake) = fake();
        fake.end.send(()).unwrap();
        assert!(!ssip.busy());
        ssip.start(&Utterance {
            rate: 10.0,
            pitch: 1.5,
            volume: 0.5,
            ..utterance("hello\n.hidden dot\r\nbye")
        })
        .expect("queued");
        assert!(wait_until(|| !ssip.busy()), "the end report frees it");
        let sent = fake.sent.lock().unwrap().clone();
        assert!(sent.contains("SET self RATE 100\r\n"), "{sent}");
        assert!(sent.contains("SET self PITCH 50\r\n"), "{sent}");
        assert!(sent.contains("SET self VOLUME 0\r\n"), "{sent}");
        assert!(
            sent.contains("SPEAK\r\nhello\r\n..hidden dot\r\nbye\r\n.\r\n"),
            "{sent}"
        );
    }

    #[test]
    fn cancel_ends_the_message_at_once() {
        let (mut ssip, fake) = fake();
        ssip.start(&utterance("long")).expect("queued");
        assert!(ssip.busy());
        ssip.cancel();
        assert!(!ssip.busy());
        assert!(fake.sent.lock().unwrap().contains("CANCEL self\r\n"));
    }

    #[test]
    fn the_ends_heard_are_not_kept_past_the_next_message() {
        let (mut ssip, _fake) = fake();
        // A long run's worth of messages the service reported over.
        ssip.heard.lock().unwrap().over.extend(1..=10_000);
        ssip.start(&utterance("next")).expect("queued");
        let heard = ssip.heard.lock().unwrap();
        assert!(heard.over.len() <= 1, "{} ends kept", heard.over.len());
        assert!(heard.over.iter().all(|&id| id == 7));
        drop(heard);
        assert!(ssip.busy());
    }

    #[test]
    fn a_voice_is_named_and_unset_again_and_an_unknown_one_is_no_error() {
        let (mut ssip, fake) = fake();
        ssip.start(&Utterance {
            voice: Some("Alice".into()),
            ..utterance("a")
        })
        .expect("queued");
        ssip.cancel();
        ssip.start(&utterance("b")).expect("queued");
        ssip.cancel();
        ssip.start(&Utterance {
            voice: Some("nobody".into()),
            ..utterance("c")
        })
        .expect("an unknown voice still speaks");
        let sent = fake.sent.lock().unwrap().clone();
        assert!(
            sent.contains("SET self SYNTHESIS_VOICE Alice\r\n"),
            "{sent}"
        );
        assert!(sent.contains("SET self VOICE_TYPE MALE1\r\n"), "{sent}");
    }

    #[test]
    fn a_voice_with_a_line_break_cannot_send_a_command_of_its_own() {
        let (mut ssip, fake) = fake();
        ssip.start(&Utterance {
            voice: Some("Alice\r\nSET self PRIORITY important".into()),
            ..utterance("plain")
        })
        .expect("speaks in the default voice");
        let sent = fake.sent.lock().unwrap().clone();
        assert!(!sent.contains("PRIORITY"), "{sent}");
        assert!(!sent.contains("SYNTHESIS_VOICE"), "{sent}");
        assert!(sent.contains("SPEAK\r\nplain\r\n.\r\n"), "{sent}");
    }

    #[test]
    fn voices_are_read_from_the_list() {
        let (mut ssip, _fake) = fake();
        let voices = ssip.voices().expect("the list");
        assert_eq!(
            voices,
            vec![
                VoiceInfo {
                    id: "Alice".into(),
                    name: "Alice".into(),
                    lang: "en-US".into()
                },
                VoiceInfo {
                    id: "Bob".into(),
                    name: "Bob".into(),
                    lang: "de".into()
                },
            ]
        );
    }

    #[test]
    fn a_closed_connection_is_never_busy_and_commands_fail() {
        let (client, mut server) = UnixStream::pair().unwrap();
        let replier = std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            for _ in 0..3 {
                let _ = server.read(&mut buf);
                server.write_all(b"208 OK\r\n").unwrap();
            }
            // Gone mid-run.
        });
        let mut ssip = Ssip::connect(client).expect("the handshake");
        replier.join().unwrap();
        assert!(wait_until(|| ssip.heard.lock().unwrap().closed));
        assert!(!ssip.alive());
        ssip.current = Some(3);
        assert!(!ssip.busy());
        assert!(ssip.voices().is_err());
    }

    #[test]
    fn the_socket_is_found_where_the_service_puts_it() {
        assert_eq!(
            socket_path(Some("unix_socket:/tmp/s.sock".into()), None, None),
            Ok(PathBuf::from("/tmp/s.sock"))
        );
        assert!(
            socket_path(Some("inet_socket:127.0.0.1:6560".into()), None, None)
                .unwrap_err()
                .contains("unix_socket")
        );
        assert_eq!(
            socket_path(None, Some("/run/user/1000".into()), Some("/home/a".into())),
            Ok(PathBuf::from(
                "/run/user/1000/speech-dispatcher/speechd.sock"
            ))
        );
        assert_eq!(
            socket_path(Some(String::new()), None, Some("/home/a".into())),
            Ok(PathBuf::from(
                "/home/a/.cache/speech-dispatcher/speechd.sock"
            ))
        );
        assert!(socket_path(None, None, None).is_err());
    }

    #[test]
    fn a_service_that_is_not_installed_says_so() {
        let dir = std::env::temp_dir().join(format!("lumen-speech-ssip-{}", std::process::id()));
        let error =
            connect_or_spawn(&dir.join("none.sock"), "lumen-speech-no-such-program").unwrap_err();
        assert!(error.contains("not installed"), "{error}");
    }

    #[test]
    fn a_running_service_is_connected_to_without_starting_another() {
        let dir =
            std::env::temp_dir().join(format!("lumen-speech-ssip-listen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("speechd.sock");
        let _listener = UnixListener::bind(&path).unwrap();
        assert!(connect_or_spawn(&path, "lumen-speech-no-such-program").is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
