#![forbid(unsafe_code)]
// The modes of the key files, and the separator in every path.
#![cfg(unix)]

//! `plasma-setvars` against that of go-zenon-v1 (`tools/go-v1-plasma-setvars`).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, TcpListener, TcpStream};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use zenon_app::goflag::parse_go_duration;
use zenon_app::plasma_setvars::bid::{plasma_bid, Quote};
use zenon_app::plasma_setvars::rpc::{Client, Momentum};
use zenon_common::encoding::hex::encode_hex;
use zenon_common::fs_lock::ScratchDir;
use zenon_common::go_url::GoUrl;
use zenon_node::rpc::transport::ws::{accept_key, encode_frame};

const PROGRAM: &str = env!("CARGO_BIN_EXE_plasma-setvars");
const PING: u8 = 0x89;

fn recorded(part: &str) -> Value {
    let mut all: Value =
        serde_json::from_str(include_str!("fixtures/go_v1_plasma_setvars.json")).unwrap();
    all[part].take()
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// Does `work` for every item, eight at a time, and fails with all that it finds.
fn check_all(items: &[Value], work: impl Fn(&Value) -> Option<String> + Sync) {
    let next = AtomicUsize::new(0);
    let wrong = Mutex::new(Vec::new());
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                while let Some(item) = items.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if let Some(difference) = work(item) {
                        let name = text(&item["name"]);
                        wrong.lock().unwrap().push(format!("{name}: {difference}"));
                    }
                }
            });
        }
    });
    let wrong = wrong.into_inner().unwrap();
    assert!(
        !items.is_empty() && wrong.is_empty(),
        "{}",
        wrong.join("\n")
    );
}

fn parsed(raw: &str) -> String {
    match GoUrl::parse(raw) {
        Err(reason) => format!("!{reason}"),
        Ok(url) => {
            let (host, port) = url.host_and_port();
            let credentials = url.credentials.as_deref().map_or("-".into(), encode_hex);
            [
                &url.without_credentials(),
                &url.request_uri(),
                host,
                port,
                &credentials,
            ]
            .join(" ")
        }
    }
}

/// An error of go-zenon-v1 without what it quotes of a URL.
fn hidden(error: &str) -> String {
    match (error.find('"'), error.rfind('"')) {
        (Some(from), Some(to)) => [&error[..from], "\"<redacted>\"", &error[to + 1..]].concat(),
        _ => error.to_owned(),
    }
}

/// That of a URL that it cannot read. The URL itself is hidden there too, but not in the reason.
fn hidden_reason(error: &str) -> String {
    const START: &str = "parse --rpc URL: parse \"<redacted>\"";
    match error.strip_prefix(START) {
        Some(reason) => START.to_owned() + &hidden(reason),
        None => error.to_owned(),
    }
}

/// `url.Parse`, and `newRPCClient` with it.
#[test]
fn urls_are_read_like_in_go_v1() {
    let urls = recorded("urls");
    for case in list(&urls["list"]) {
        let raw = text(&case["url"]);
        assert_eq!(parsed(raw), text(&case["parsed"]), "{raw:?}");
        let error = Client::new(raw, Duration::ZERO).err().unwrap_or_default();
        let mut want = hidden_reason(text(&case["client"]));
        let url = GoUrl::parse(raw.trim());
        // What go-zenon-v1 shows. An `@` in it does not end a name and a password.
        let is_shown = |url: &GoUrl| !url.without_credentials().contains('@');
        if !url.as_ref().map_or(true, is_shown) {
            want = hidden(&want);
        }
        // Recorded for the URLs that Go can send a request to. It writes other letters as punycode.
        if let Some(host) = case["host"].as_str().filter(|_| raw.is_ascii()) {
            assert_eq!(url.as_ref().unwrap().host_header(), host, "{raw:?}");
        }
        match url {
            Ok(url) if want.is_empty() && matches!(url.scheme.as_str(), "https" | "wss") => {
                assert!(error.contains(" needs TLS, "), "{raw:?}: {error}");
            }
            _ => assert_eq!(error, want, "{raw:?}"),
        }
        assert!(!error.contains("s3cret"), "{raw:?}: {error}");
    }
    let characters = urls["characters"].as_object().unwrap();
    assert_eq!(characters.len(), 6);
    for (format, results) in characters {
        for (n, result) in list(results).iter().enumerate() {
            let byte = (n / 2) as u8;
            let character = match n % 2 {
                0 => char::from(byte).to_string(),
                _ => format!("%{byte:02x}"),
            };
            let raw = format.replace("%s", &character).replace("%%", "%");
            assert_eq!(parsed(&raw), text(result), "{raw:?}");
        }
    }
}

/// `time.ParseDuration`.
#[test]
fn durations_are_read_like_in_go() {
    for (text, nanoseconds) in recorded("durations").as_object().unwrap() {
        assert_eq!(parse_go_duration(text), nanoseconds.as_i64(), "{text:?}");
    }
}

/// `computeTxPlasmaAndDifficulty`.
#[test]
fn bids_are_those_of_go_v1() {
    let bids = recorded("bids");
    assert_eq!(list(&bids).len(), 2_500);
    for bid in list(&bids) {
        let (numbers, result) = text(bid).split_once(" = ").unwrap();
        let numbers: Vec<u64> = numbers.split(' ').map(|n| n.parse().unwrap()).collect();
        let [base, available, fused, difficulty, with_prices, fusion, work, headroom] = numbers[..]
        else {
            panic!("{bid}");
        };
        let quote = Quote {
            available,
            base,
            difficulty,
            fused,
        };
        let prices = (with_prices == 1).then_some((fusion, work));
        let bid = match plasma_bid(&quote, prices, headroom) {
            Ok((fused, difficulty)) => format!("{fused} {difficulty}"),
            Err(err) => err,
        };
        assert_eq!(bid, result, "{numbers:?}");
    }
}

/// The bytes of a Go string that is written in ASCII, with `<long:N>` for N letters.
fn unquote(text: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if let Some((n, after)) = rest.strip_prefix("<long:").and_then(|r| r.split_once('>')) {
            bytes.resize(bytes.len() + n.parse::<usize>().unwrap(), b'x');
            rest = after;
            continue;
        }
        rest = &rest[1..];
        if c != '\\' {
            bytes.push(c as u8);
            continue;
        }
        let digits = match rest.as_bytes()[0] {
            b'x' => 2,
            b'u' => 4,
            c => {
                rest = &rest[1..];
                bytes.push(match c {
                    b'a' => 7,
                    b'b' => 8,
                    b't' => b'\t',
                    b'n' => b'\n',
                    b'v' => 11,
                    b'f' => 12,
                    b'r' => b'\r',
                    c => c,
                });
                continue;
            }
        };
        let code = u32::from_str_radix(&rest[1..=digits], 16).unwrap();
        match digits {
            2 => bytes.push(code as u8),
            _ => bytes.extend(char::from_u32(code).unwrap().to_string().bytes()),
        }
        rest = &rest[1 + digits..];
    }
    bytes
}

/// The head of a request, up to its empty line.
fn read_head(from: &mut impl BufRead) -> String {
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        if from.read_line(&mut head).unwrap() == 0 {
            break;
        }
    }
    head
}

/// The value of a line of the head.
fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    let mut lines = head.lines();
    lines.find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
}

fn read_body(from: &mut impl Read, head: &str) -> String {
    let mut body = vec![0; header(head, "Content-Length").unwrap().parse().unwrap()];
    from.read_exact(&mut body).unwrap();
    String::from_utf8(body).unwrap()
}

/// The first byte and the text of a frame from a client, or nothing at the end.
fn read_frame(from: &mut impl Read) -> Option<(u8, String)> {
    let mut start = [0; 2];
    from.read_exact(&mut start).ok()?;
    assert_eq!(start[1] & 0x80, 0x80, "a client masks its frames");
    let mut length = usize::from(start[1] & 0x7f);
    if length == 126 {
        let mut long = [0; 2];
        from.read_exact(&mut long).unwrap();
        length = usize::from(u16::from_be_bytes(long));
    }
    let mut mask = [0; 4];
    from.read_exact(&mut mask).unwrap();
    let mut payload = vec![0; length];
    from.read_exact(&mut payload).unwrap();
    for (byte, mask) in payload.iter_mut().zip(mask.iter().cycle()) {
        *byte ^= mask;
    }
    Some((start[0], String::from_utf8(payload).unwrap()))
}

/// Tells the threads of a test that it is over, also when it has failed.
struct Finish<'a>(&'a AtomicBool);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The next connection, or nothing once the client is done.
fn accept(listener: &TcpListener, done: &AtomicBool) -> Option<TcpStream> {
    listener.set_nonblocking(true).unwrap();
    while !done.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((conn, _)) => {
                conn.set_nonblocking(false).unwrap();
                return Some(conn);
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(err) => panic!("{err}"),
        }
    }
    None
}

/// Answers one connection like `record` of the recorder, and returns what came.
fn answer_once(mut conn: TcpStream, call: &Value, done: &AtomicBool) -> (String, String) {
    let mut from = BufReader::new(conn.try_clone().unwrap());
    let head = read_head(&mut from);
    let mut got = head.clone();
    let mut accept = String::new();
    // Whoever has seen enough goes, also in the middle of an answer.
    let mut send = |text: &str| {
        let _ = conn.write_all(&unquote(text));
    };
    if let Some(key) = header(&head, "Sec-WebSocket-Key") {
        got = got.replace(key, "<key>");
        accept = accept_key(key.as_bytes());
        send(&text(&call["answer"]).replace("<accept>", &accept));
        let frames = text(&call["frames"]);
        if call["answer"] == "" && call["hold"] != json!(true) {
            // It goes without a word.
        } else if let Some((byte, payload)) = read_frame(&mut from) {
            got += &format!("<{byte:02x}>{payload}");
            send(frames);
            if !frames.is_empty() {
                conn.shutdown(Shutdown::Write).unwrap();
                while let Some((byte, payload)) = read_frame(&mut from) {
                    got += &format!("<{byte:02x}>{payload}");
                }
            }
        }
    } else {
        got += &read_body(&mut from, &head);
        send(&text(&call["answer"]).replace("<id>", "1"));
    }
    while call["hold"] == json!(true) && !done.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(5));
    }
    let _ = conn.shutdown(Shutdown::Write);
    // Otherwise what has not been read would make the kernel throw away the answer.
    let _ = from.read_to_end(&mut Vec::new());
    (got, accept)
}

fn call_difference(call: &Value) -> Option<String> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let port = address.split_once(':').unwrap().1;
    // Port 1 is not taken on a machine without inetd.
    let closed = "127.0.0.1:1";
    let url = match text(&call["url"]) {
        "" if call["ws"] == json!(true) => "ws://<address>",
        "" => "http://<address>",
        url => url,
    };
    let url = url
        .replace("<address>", &address)
        .replace("<closed>", closed);
    let limit = |name: &str| Duration::from_millis(call[name].as_u64().unwrap_or(60_000));

    let mut client = Client::new(&url, limit("timeout")).unwrap();
    let done = AtomicBool::new(false);
    let (result, seen) = thread::scope(|scope| {
        let server = scope.spawn(|| {
            let conn = accept(&listener, &done);
            conn.map_or_else(Default::default, |conn| answer_once(conn, call, &done))
        });
        let deadline = Instant::now() + limit("deadline");
        let params = json!(["param", 1]);
        let finish = Finish(&done);
        let result = client.call::<Momentum>("a.method", params, deadline);
        drop(finish);
        (result, server.join().unwrap())
    });
    let (request, accept) = seen;

    let null = call["null"] == json!(true);
    let result = match result {
        Ok(Some(momentum)) => Ok(momentum),
        Ok(None) if null => Ok(Momentum::default()),
        Ok(None) => Err("a.method: empty or null JSON-RPC result".into()),
        Err(err) => Err(err),
    };
    let result = match result {
        Err(err) => {
            let mut err = err
                .replace(&address, "<address>")
                .replace(closed, "<closed>");
            err = err.replace(&format!(":{port}"), ":<port>");
            if !accept.is_empty() {
                err = err.replace(&accept, "<accept>");
            }
            // The address of the client itself.
            if let Some((before, (_, after))) = err
                .split_once("127.0.0.1:")
                .and_then(|(before, rest)| Some((before, rest.split_once("->")?)))
            {
                err = format!("{before}<local>->{after}");
            }
            json!(err)
        }
        Ok(m) if m.hash.len() > 1_000 => json!({"hash": m.hash.len(), "height": m.height}),
        Ok(m) => json!({
            "version": m.version,
            "chainIdentifier": m.chain_identifier,
            "hash": m.hash,
            "height": m.height,
            "nextFusionPrice": m.next_fusion_price,
            "nextWorkPrice": m.next_work_price,
        }),
    };
    let mut want = &call["error"];
    if want.is_null() {
        want = &call["value"];
    }
    if result != *want {
        return Some(format!("{result}\n   not {want}"));
    }
    // This client does not say what it is, and takes no compressed answers.
    let lines = text(&call["request"]).split_inclusive('\n');
    let others = ["User-Agent: ", "Accept-Encoding: "];
    let want: String = lines
        .filter(|line| !others.iter().any(|other| line.starts_with(other)))
        .collect();
    let request = request.replace(&address, "<address>");
    (request != want).then(|| format!("{request:?}\n   not {want:?}"))
}

/// `rpcClient.call` with what servers can answer.
#[test]
fn answers_of_servers_are_read_like_in_go_v1() {
    check_all(list(&recorded("calls")), call_difference);
}

/// A node that answers each method with the next answer of the script, and the last one again.
struct Node {
    script: BTreeMap<String, Vec<String>>,
    asked: Mutex<BTreeMap<String, usize>>,
    requests: Mutex<Vec<String>>,
}

impl Node {
    fn answer(&self, auth: &str, body: &str) -> String {
        let request: Value = serde_json::from_str(body).unwrap();
        let method = text(&request["method"]);
        let line = format!("{method} {} {auth}", request["params"]);
        self.requests.lock().unwrap().push(line.trim().to_owned());
        let answers = &self.script[method];
        let mut asked = self.asked.lock().unwrap();
        let asked = asked.entry(method.to_owned()).or_default();
        let answer = &answers[(*asked).min(answers.len() - 1)];
        *asked += 1;
        format!(r#"{{"jsonrpc":"2.0","id":{},{answer}}}"#, request["id"])
    }

    fn serve(&self, mut conn: TcpStream) {
        let mut from = BufReader::new(conn.try_clone().unwrap());
        let head = read_head(&mut from);
        let auth = header(&head, "Authorization").unwrap_or_default();
        if let Some(key) = header(&head, "Sec-WebSocket-Key") {
            let accept = accept_key(key.as_bytes());
            write!(conn, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n").unwrap();
            while let Some((0x81, body)) = read_frame(&mut from) {
                conn.write_all(&encode_frame(PING & 0xf, b"", None))
                    .unwrap();
                let answer = self.answer(auth, &body);
                conn.write_all(&encode_frame(1, answer.as_bytes(), None))
                    .unwrap();
                assert_eq!(read_frame(&mut from), Some((0x8a, String::new())));
            }
        } else if !head.is_empty() {
            let answer = self.answer(auth, &read_body(&mut from, &head));
            let length = answer.len();
            write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n{answer}"
            )
            .unwrap();
        }
    }
}

fn lines(value: &Value) -> Vec<String> {
    let lines = list(value).iter().map(|line| text(line).to_owned());
    lines.collect()
}

fn everything(pipe: Option<impl Read>) -> Vec<u8> {
    let mut all = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut all).unwrap();
    }
    all
}

/// Lets the program run with the node of a recorded run, whose address `command` gets. Also returns
/// what the node was asked.
fn run_with_node(run: &Value, command: impl FnOnce(&str) -> Command) -> (Output, Vec<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let script = run["node"].as_object().into_iter().flatten();
    let node = Node {
        script: script.map(|(m, a)| (m.clone(), lines(a))).collect(),
        asked: Mutex::default(),
        requests: Mutex::default(),
    };
    let done = AtomicBool::new(false);
    let output = thread::scope(|scope| {
        scope.spawn(|| {
            while let Some(conn) = accept(&listener, &done) {
                scope.spawn(|| node.serve(conn));
            }
        });
        let _finish = Finish(&done);
        let mut program = command(&address).spawn().unwrap();
        let (stdout, stderr) = (program.stdout.take(), program.stderr.take());
        let stdout = scope.spawn(|| everything(stdout));
        let stderr = scope.spawn(|| everything(stderr));
        // One that never ends must not hold up the tests: no run takes more than some seconds.
        let limit = Instant::now() + Duration::from_secs(60);
        let status = loop {
            match program.try_wait().unwrap() {
                Some(status) => break status,
                None if Instant::now() >= limit => {
                    program.kill().unwrap();
                    break program.wait().unwrap();
                }
                None => thread::sleep(Duration::from_millis(2)),
            }
        };
        let (stdout, stderr) = (stdout.join().unwrap(), stderr.join().unwrap());
        Output {
            status,
            stdout,
            stderr,
        }
    });
    (output, node.requests.into_inner().unwrap())
}

/// The program with the arguments and the environment of a recorded run.
fn program(run: &Value, fill: impl Fn(&str) -> String) -> Command {
    let mut command = Command::new(PROGRAM);
    command.stdin(Stdio::null());
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command.args(list(&run["args"]).iter().map(|arg| fill(text(arg))));
    command.env_clear();
    for (name, value) in run["env"].as_object().into_iter().flatten() {
        command.env(name, OsString::from_vec(text(value).into()));
    }
    command
}

fn run_difference(key_files: &Value, run: &Value) -> Option<String> {
    let name = text(&run["name"]);
    let dir = ScratchDir::new("zenon-app-setvars").unwrap();
    let dir = dir.path().canonicalize().unwrap();
    for (file, content) in run["files"].as_object().into_iter().flatten() {
        let path = dir.join(file);
        let key_file = text(content).trim_matches(['<', '>']);
        // JSON has no bytes: the others are letters of Latin-1.
        let content = match key_files[key_file].as_str() {
            Some(content) => content.into(),
            None => unquote(
                &text(content)
                    .replace("<fc>", "\\xfc")
                    .replace("<df>", "\\xdf"),
            ),
        };
        fs::write(&path, content).unwrap();
        let mode = match run["mode"].as_u64() {
            Some(mode) => mode as u32,
            None if name.ends_with("_mode_0") => 0,
            None => 0o600,
        };
        fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
        // Nothing is refused to root of a container.
        if mode == 0 && fs::read(&path).is_ok() {
            return None;
        }
    }

    let place = dir.to_str().unwrap();
    let mut node = String::new();
    let (output, mut requests) = run_with_node(run, |address| {
        address.clone_into(&mut node);
        let mut command = program(run, |text| {
            text.replace("<url>", &format!("http://{address}"))
                .replace("<ws>", &format!("ws://{address}"))
                .replace("<address>", address)
                .replace("<D>", place)
        });
        command.current_dir(&dir);
        command
    });
    let shown = |bytes: Vec<u8>| {
        let text = String::from_utf8(bytes).unwrap();
        text.replace(&node, "<address>").replace(place, "<D>")
    };
    let mut want = lines(&run["requests"]);
    if name.starts_with("wait_in_vain") {
        // How often it has asked depends on the machine.
        requests.dedup();
        want.dedup();
    }
    let (stdout, stderr) = (shown(output.stdout), shown(output.stderr));
    let code = json!(output.status.code());
    let name = "plasma-setvars: ";
    let want_stderr = match text(&run["stderr"]).strip_prefix(name) {
        Some(error) => name.to_owned() + &hidden_reason(error),
        None => text(&run["stderr"]).to_owned(),
    };
    let same = code == run["code"] && stdout == run["stdout"] && stderr == want_stderr;
    (!same || requests != want).then(|| {
        format!(
            "exit code {code} not {}\n{stdout}{stderr}{requests:#?}\n   not\n{}{}{want:#?}",
            run["code"],
            text(&run["stdout"]),
            want_stderr
        )
    })
}

/// The program itself, with a node that says what the script says.
#[test]
fn runs_are_those_of_go_v1() {
    let key_files = recorded("key_files");
    check_all(list(&recorded("runs")), |run| {
        run_difference(&key_files, run)
    });
}

/// go-zenon-v1 can do it. Without arguments it asks the testnet.
#[test]
fn there_is_no_tls() {
    for (args, url) in [
        (&[][..], "https://testnet.zenon.info:35997"),
        (&["-rpc", "wss://alice:s3cret@h/x"], "wss://h/x"),
    ] {
        let output = Command::new(PROGRAM).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, b"");
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            format!("plasma-setvars: --rpc {url} needs TLS, which this program does not have: use an http:// or ws:// endpoint, that of a node on this machine or of a tunnel to one\n")
        );
    }
}

/// All that is shown for a URL where nobody answers: the URL, and an error.
fn shown(raw: &str) -> Vec<String> {
    match Client::new(raw, Duration::from_secs(60)) {
        Err(err) => vec![err],
        Ok(mut client) => {
            // Without time, no name server is asked for a piece of a password.
            let url = GoUrl::parse(raw.trim()).unwrap();
            let is_address = url.host_and_port().0.parse::<IpAddr>().is_ok();
            let time = Duration::from_secs(if is_address { 60 } else { 0 });
            let result = client.call::<Momentum>("a.method", json!([]), Instant::now() + time);
            vec![client.shown_url(), result.unwrap_err()]
        }
    }
}

/// `/` and others end the host of a URL, also when they are meant as a letter of the password. Then
/// the start of the password is the port, and its rest is shown with the URL in go-zenon-v1.
#[test]
fn no_error_has_a_piece_of_a_password() {
    const SCHEMES: [&str; 6] = ["http://", " http://", "https://", "ws://", "wss://", ""];
    const SIGNS: [&str; 22] = [
        "", "/", "?", "#", ":", "@", "%", "%40", "%2f", "\"", "'", "`", "\\", " ", "[", "]", "&",
        "//", "://", ".", "\n", "\u{e9}",
    ];
    // Nobody listens on these ports.
    let pieces = [
        ["s3a", "s3b", "s3c"],
        ["71", "73", "79"],
        ["71", "s3b", "79"],
        ["s3a", "73", "s3c"],
    ];
    let mut wrong = Vec::new();
    let mut check = |raw: String, [a, b, c]: [&str; 3]| {
        let shown = shown(&raw);
        if [a, b, c]
            .iter()
            .any(|p| shown.iter().any(|s| s.contains(p)))
        {
            wrong.push(format!("{raw:?}: {shown:?}"));
        }
    };
    for scheme in SCHEMES {
        // The name is the host then.
        for name in ["alice", "127.0.0.1"] {
            for [a, b, c] in pieces {
                for first in SIGNS {
                    for second in SIGNS {
                        // The `@` can be escaped, too.
                        for at in ["@", "%40"] {
                            let raw =
                                format!("{scheme}{name}:{a}{first}{b}{second}{c}{at}127.0.0.1:1");
                            check(raw, [a, b, c]);
                        }
                    }
                }
            }
        }
    }
    // What is escaped in a password is not when the URL is shown.
    check("http://127.0.0.1:1/%7331 ?%40h".into(), ["s31"; 3]);
    check("ws://[::1%25s31]:1/%40h".into(), ["s31"; 3]);
    check("http:127.0.0.1:s31%40h".into(), ["s31"; 3]);
    let some = wrong.iter().take(20).cloned().collect::<Vec<_>>();
    assert!(wrong.is_empty(), "{}: {}", wrong.len(), some.join("\n"));
    // What is shown of a URL whose password is where it belongs, also with an escaped `@` in it.
    let refused = "connect: connection refused";
    for credentials in ["alice:s3@b:71", "alice:s3%40b", "al%40ice:s3"] {
        assert_eq!(
            shown(&format!("http://{credentials}@127.0.0.1:1/x")),
            [
                "http://127.0.0.1:1/x".to_owned(),
                format!("Post \"http://127.0.0.1:1/x\": dial tcp 127.0.0.1:1: {refused}")
            ]
        );
    }
    assert_eq!(
        shown("ws://127.0.0.1:1/x@h"),
        [
            "<redacted>".to_owned(),
            format!("ws dial <redacted>: dial tcp <redacted>: {refused}")
        ]
    );
    // Digits that are too many for a port.
    let wrong = "dial tcp: address <redacted>: invalid port";
    for (url, error) in [
        ("http://alice:717171/73@h", "Post \"<redacted>\": "),
        ("ws://alice:717171/73@h", "ws dial <redacted>: "),
    ] {
        assert_eq!(shown(url), ["<redacted>", &format!("{error}{wrong}")]);
    }
}

/// The start of the password can be the port of a server, too.
#[test]
fn nothing_of_a_wrong_url_is_shown_when_somebody_answers() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let call = |scheme: &str, answer: Option<&str>| {
        let url = format!("{scheme}://{address}/word@h");
        let mut client = Client::new(&url, Duration::from_secs(60)).unwrap();
        thread::scope(|scope| {
            let server = scope.spawn(|| {
                let (mut conn, _) = listener.accept().unwrap();
                let mut from = BufReader::new(conn.try_clone().unwrap());
                let head = read_head(&mut from);
                if scheme == "http" {
                    read_body(&mut from, &head);
                }
                // Without an answer, it waits until the client goes.
                match answer {
                    Some(answer) => conn.write_all(answer.as_bytes()).unwrap(),
                    None => drop(from.read_to_end(&mut Vec::new())),
                }
            });
            let time = answer.map_or(Duration::from_millis(300), |_| Duration::from_secs(60));
            let result = client.call::<Momentum>("a.method", json!([]), Instant::now() + time);
            server.join().unwrap();
            result.unwrap_err()
        })
    };
    for (scheme, answer, error) in [
        ("http", Some("HTTP/1.1 500 No\r\n\r\nno"), "HTTP 500 from <redacted>: no"),
        ("http", Some("no\r\n"), "Post \"<redacted>\": net/http: HTTP/1.x transport connection broken: malformed HTTP response \"no\""),
        ("http", None, "Post \"<redacted>\": context deadline exceeded"),
        ("ws", None, "ws handshake read response: read tcp <redacted>: i/o timeout"),
    ] {
        assert_eq!(call(scheme, answer), error);
    }

    let runs = recorded("runs");
    let run = list(&runs).iter().find(|run| run["name"] == "get").unwrap();
    let (output, _) = run_with_node(run, |address| {
        program(run, |text| {
            text.replace("<url>", &format!("http://{address}/word@h"))
        })
    });
    let shown = text(&run["stdout"]).replace("http://<address>", "<redacted>");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), shown);
    assert_eq!(output.status.code(), Some(0));
}

/// Without `-rpc` before it, a URL is an argument like others.
#[test]
fn a_url_in_a_wrong_place_is_not_shown() {
    let runs: [&[&[u8]]; 12] = [
        &[b"http://alice:s3cret@h"],
        &[b"-get", b"x", b"http://alice:s3 cret@h"],
        &[b"-index", b"http://alice:s3cret@h"],
        &[b"-get=http://alice:s3cret@h"],
        &[b"-http://alice:s3cret@h"],
        &[b"-rpc=http://alice:s3cret\xe4@h"],
        // The name of a flag ends at a `=`.
        &[b"-http://alice:s3=cret@h"],
        &[b"-get", b"--ws://alice:s3=cret%40h"],
        &[b"-alice:s3=cret@h"],
        &[b"http://alice:s3cret%40h"],
        &[b"-index=http://alice:s3cret%40h"],
        &[b"-rpc=http://alice:s3cret\xe4%40h"],
    ];
    for args in runs {
        let args = args.iter().map(|arg| OsString::from_vec(arg.to_vec()));
        let output = Command::new(PROGRAM).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!error.contains("s3"), "{error}");
        let end = "plasma-setvars: an argument with an @ is wrong and not shown: a URL goes after --rpc\n";
        assert!(error.ends_with(end), "{error}");
    }
    // Other unknown flags are shown, also with a URL after them.
    for args in [
        &["-rcp=http://alice:s3@h"][..],
        &["-rcp", "http://alice:s3@h"],
        &["-rpc=http://alice:s3@h", "-rcp"],
    ] {
        let output = Command::new(PROGRAM).args(args).output().unwrap();
        let error = String::from_utf8(output.stderr).unwrap();
        let end = "\nplasma-setvars: flag provided but not defined: -rcp\n";
        assert!(error.ends_with(end) && !error.contains("s3"), "{error}");
    }
}

/// The signal for it ends a program in Go.
#[test]
fn nothing_is_published_when_nobody_reads_the_output() {
    let runs = recorded("runs");
    let sends = |run: &&Value| run["name"] == "send_without_waiting";
    let run = list(&runs).iter().find(sends).unwrap();
    let asked = lines(&run["requests"]);
    assert!(asked.iter().any(|line| line.contains("publish")));
    let (output, requests) = run_with_node(run, |address| {
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        let mut command = program(run, |text| {
            text.replace("<url>", &format!("http://{address}"))
        });
        command.stdout(writer);
        command
    });
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8(output.stderr).unwrap();
    assert_eq!(error, "plasma-setvars: write stdout: broken pipe\n");
    assert_eq!(requests, asked[..2]);
}

/// Nor does it end in a panic.
#[test]
fn the_exit_code_does_not_need_a_reader_of_the_errors() {
    for (args, code) in [(["-help"], 0), (["-nothing"], 2), (["-rpc=ftp://h"], 1)] {
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        let status = Command::new(PROGRAM).args(args).stderr(writer).status();
        assert_eq!(status.unwrap().code(), Some(code), "{args:?}");
    }
}
