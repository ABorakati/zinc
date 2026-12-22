use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::JoinHandle;

use super::*;

struct Running {
    server: Arc<HttpServer>,
    thread: JoinHandle<()>,
    handled: Arc<AtomicUsize>,
}

impl Running {
    fn start() -> Self {
        Self::with_limits(Limits::default())
    }

    /// Answers with what it got, which paths change:
    /// `/slow` after 400 ms, `/unread` without reading the body, `/panic` not at all.
    fn with_limits(limits: Limits) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let mut server = HttpServer::new(listener).expect("address");
        server.limits = limits;
        let server = Arc::new(server);
        let handled = Arc::new(AtomicUsize::new(0));
        let (serving, count) = (Arc::clone(&server), Arc::clone(&handled));
        let thread = std::thread::spawn(move || {
            serving.serve(move |request| {
                count.fetch_add(1, Ordering::SeqCst);
                answer(request)
            });
        });
        Self {
            server,
            thread,
            handled,
        }
    }

    fn connect(&self) -> TcpStream {
        let stream = TcpStream::connect(self.server.addr).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .expect("timeout");
        stream
    }

    /// Sends `requests`, and nothing more, and returns all that comes back.
    fn ask(&self, requests: &str) -> String {
        let mut client = self.connect();
        client.write_all(requests.as_bytes()).expect("send");
        client.shutdown(Shutdown::Write).expect("end of requests");
        read_all(&mut client)
    }

    fn end(self) -> Duration {
        let started = Instant::now();
        self.server.drain();
        self.thread.join().expect("server");
        started.elapsed()
    }
}

fn answer(mut request: Request<'_>) -> Response {
    match request.path.as_str() {
        "/slow" => std::thread::sleep(Duration::from_millis(400)),
        "/unread" => return Response::new(200, "unread"),
        "/empty" => return Response::new(204, "never sent"),
        "/panic" => panic!("on purpose"),
        _ => {}
    }
    let mut body = Vec::new();
    match request.body.read_to_end(&mut body) {
        Ok(_) => Response::new(200, format!("<{} {}>", request.method, body.len())),
        Err(_) => Response::new(400, "<bad body>"),
    }
}

/// Until the server ends the connection, which it must do without a reset.
fn read_all(client: &mut TcpStream) -> String {
    let mut out = Vec::new();
    client.read_to_end(&mut out).expect("answers, then the end");
    String::from_utf8_lossy(&out).into_owned()
}

/// Reads one answer of a connection that stays open.
fn read_one(client: &mut TcpStream) -> String {
    let mut out = Vec::new();
    let mut byte = [0];
    while !out.ends_with(b">") {
        assert_eq!(client.read(&mut byte).expect("answer"), 1, "closed");
        out.push(byte[0]);
    }
    String::from_utf8(out).expect("text")
}

const GET: &str = "GET / HTTP/1.1\r\nHost: x\r\n\r\n";

fn count(answers: &str) -> usize {
    answers.matches("HTTP/1.").count()
}

#[test]
fn a_connection_serves_several_requests_and_a_drain_ends_it_after_the_open_one() {
    let running = Running::start();
    let mut client = running.connect();
    for _ in 0..3 {
        client
            .write_all(b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\n\r\nabc")
            .expect("send");
        let answer = read_one(&mut client);
        assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
        assert!(answer.contains("\r\ncontent-length: 8\r\n"), "{answer}");
        assert!(answer.contains(" GMT\r\n"), "{answer}");
        assert!(answer.ends_with("\r\n\r\n<POST 3>"), "{answer}");
    }
    client
        .write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\n\r\n")
        .expect("send");
    let mut idle = running.connect();
    idle.write_all(GET.as_bytes()).expect("send");
    read_one(&mut idle);
    std::thread::sleep(Duration::from_millis(50));
    assert!(running.end() < Duration::from_secs(3), "idle clients do not delay it");
    let last = read_all(&mut client);
    assert!(last.contains("\r\nconnection: close\r\n"), "{last}");
    assert!(last.ends_with("<GET 0>"), "{last}");
}

#[test]
fn a_request_ends_where_its_headers_say() {
    let running = Running::start();
    for (head, body, wanted) in [
        ("GET", "", "<GET 0>"),
        // A body that the method does not call for is not the next request.
        ("GET", "Content-Length: 27\r\n", "<GET 27>"),
        ("DELETE", "Content-Length: 27\r\n", "<DELETE 27>"),
        ("POST", "Content-Length: 27\r\nContent-Length: 27\r\n", "<POST 27>"),
    ] {
        let body = (body, if body.is_empty() { "" } else { &GET[..27] });
        let first = format!("{head} / HTTP/1.1\r\nHost: x\r\n{}\r\n{}", body.0, body.1);
        let answers = running.ask(&format!("{first}{GET}\r\n\r\n{GET}"));
        assert_eq!(count(&answers), 3, "{first}: {answers}");
        assert!(answers.contains(wanted), "{first}: {answers}");
    }
    let head = running.ask(&format!(
        "HEAD / HTTP/1.1\r\nHost: x\r\nContent-Length: 27\r\n\r\n{}{GET}",
        &GET[..27]
    ));
    assert_eq!(count(&head), 2, "{head}");
    assert_eq!(head.matches("content-length: 9").count(), 1, "{head}");
    assert!(!head.contains("<HEAD"), "{head}");
    let chunked = running.ask(&format!(
        "POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n\
         3;x=y\r\nabc\r\nA\r\n0123456789\r\n0\r\nX-Trailer: 1\r\n\r\n{GET}"
    ));
    assert!(chunked.contains("<POST 13>") && chunked.ends_with("<GET 0>"), "{chunked}");
    running.end();
}

#[test]
fn unclear_requests_are_refused_and_end_the_connection() {
    let running = Running::start();
    let long = format!("X-Long: {}\r\n", "a".repeat(MAX_HEAD_BYTES));
    let many = "X-Many: 1\r\n".repeat(200);
    for (status, headers) in [
        ("400", "Content-Length: 5\r\nContent-Length: 6\r\n"),
        ("400", "Content-Length: 5, 5\r\n"),
        ("400", "Content-Length: +5\r\n"),
        ("400", "Content-Length:\r\n"),
        ("400", "Content-Length: 99999999999999999999999\r\n"),
        ("400", "Content-Length: 5\r\nTransfer-Encoding: chunked\r\n"),
        ("400", "Transfer-Encoding: gzip\r\n"),
        ("400", "Transfer-Encoding: gzip, chunked\r\n"),
        ("400", "Transfer-Encoding: chunked, chunked\r\n"),
        ("400", "X-One: 1\nX-Two: 2\r\n"),
        ("400", "X-One: 1\n"),
        ("400", "X-One: 1\rX-Two: 2\r\n"),
        ("400", "X-One : 1\r\n"),
        ("400", "X-One: 1\r\n folded\r\n"),
        ("400", "X-One: \0\r\n"),
        ("431", &long),
        ("431", &many),
    ] {
        let answer = running.ask(&format!("POST / HTTP/1.1\r\nHost: x\r\n{headers}\r\n{GET}"));
        let shown = &headers[..headers.len().min(60)];
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {status} ")),
            "{shown:?}: {answer}"
        );
        assert_eq!(count(&answer), 1, "{shown:?}: {answer}");
    }
    for request in [
        "GET / HTTP/1.1\nHost: x\n\n",
        "GET / HTTP/2.0\r\n\r\n",
        "GET /a b HTTP/1.1\r\n\r\n",
        "\x16\x03\x01\r\n\r\n",
        "POST / HTTP/1.0\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
    ] {
        let answer = running.ask(&format!("{request}{GET}"));
        assert!(answer.starts_with("HTTP/1.1 400 "), "{request:?}: {answer}");
        assert_eq!(count(&answer), 1, "{request:?}: {answer}");
    }
    assert_eq!(running.handled.load(Ordering::SeqCst), 0);

    // The body can also break the rules, after the request was handed on.
    for body in ["zz\r\nabc\r\n0\r\n\r\n", "3\nabc\n0\n\n", "3\r\nabcd\r\n0\r\n\r\n", "3\r\nab"] {
        let answer = running.ask(&format!(
            "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n{body}"
        ));
        assert!(answer.starts_with("HTTP/1.1 400 "), "{body:?}: {answer}");
        assert_eq!(count(&answer), 1, "{body:?}: {answer}");
    }
    running.end();
}

#[test]
fn a_client_is_told_to_go_on_only_when_its_body_is_wanted() {
    let running = Running::start();
    let head = |path| format!("POST {path} HTTP/1.1\r\nExpect: 100-continue\r\nContent-Length: 3\r\n\r\n");
    let mut client = running.connect();
    client.write_all(head("/").as_bytes()).expect("send");
    let mut line = [0; 25];
    client.read_exact(&mut line).expect("go on");
    assert_eq!(&line, b"HTTP/1.1 100 Continue\r\n\r\n");
    client.write_all(b"abc").expect("send");
    assert!(read_one(&mut client).ends_with("<POST 3>"));

    let half = running.ask("POST /unread HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n");
    assert!(half.contains("\r\nconnection: close\r\n"), "{half}");

    client.write_all(head("/unread").as_bytes()).expect("send");
    let answer = read_all(&mut client);
    assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    assert!(answer.contains("\r\nconnection: close\r\n"), "{answer}");
    running.end();
}

#[test]
fn an_answer_reaches_a_client_that_is_still_sending() {
    let running = Running::start();
    let mut client = running.connect();
    let size = 40 * 1024 * 1024;
    write!(client, "POST /unread HTTP/1.1\r\nContent-Length: {size}\r\n\r\n").expect("send");
    let part = vec![b'x'; 1024 * 1024];
    for _ in 0..size / part.len() {
        client.write_all(&part).expect("still heard");
    }
    assert!(read_all(&mut client).ends_with("unread"));

    // Also when the request was refused, and the client reads only once it has sent the rest.
    for (status, head) in [
        ("400", "POST / HTTP/1.1\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\n".to_owned()),
        ("431", format!("POST / HTTP/1.1\r\nX-Long: {}", "a".repeat(MAX_HEAD_BYTES + 1))),
    ] {
        let mut client = running.connect();
        client.write_all(head.as_bytes()).expect("send");
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(30));
            client.write_all(&part).expect("still heard");
        }
        let answer = read_all(&mut client);
        assert!(answer.starts_with(&format!("HTTP/1.1 {status} ")), "{answer}");
    }

    // A small rest is skipped, and the connection goes on.
    let answers = running.ask(&format!(
        "POST /unread HTTP/1.1\r\nContent-Length: 3\r\n\r\nabc{GET}"
    ));
    assert!(answers.ends_with("<GET 0>"), "{answers}");
    running.end();
}

#[test]
fn old_clients_and_answers_without_a_body() {
    let running = Running::start();
    let old = running.ask(&format!("GET / HTTP/1.0\r\n\r\n{GET}"));
    assert!(old.starts_with("HTTP/1.0 200 OK\r\n"), "{old}");
    assert_eq!(count(&old), 1, "closes unless asked not to: {old}");
    let kept = running.ask("GET / HTTP/1.0\r\nConnection: keep-alive\r\n\r\nGET / HTTP/1.0\r\n\r\n");
    assert_eq!(count(&kept), 2, "{kept}");
    let closed = running.ask(&format!("GET / HTTP/1.1\r\nConnection: close\r\n\r\n{GET}"));
    assert_eq!(count(&closed), 1, "{closed}");
    let empty = running.ask(&format!("GET /empty HTTP/1.1\r\n\r\n{GET}"));
    assert!(empty.starts_with("HTTP/1.1 204 "), "{empty}");
    assert!(!empty.contains("never sent") && empty.ends_with("<GET 0>"), "{empty}");
    running.end();
}

#[test]
fn a_line_break_cannot_enter_a_response_header() {
    for value in ["ok\r\nSet-Cookie: a=b", "ok\nX: y", "ok\r", "ok\0"] {
        let response = Response::new(200, "")
            .with_header("X-Test", value)
            .with_header(value, "x");
        assert!(response.headers.is_empty(), "{value:?}");
    }
    let response = Response::new(200, "").with_header("X-Test", "a, b; c=\"d\"");
    assert_eq!(response.headers.len(), 1);
}

#[test]
fn a_new_client_takes_the_place_of_the_longest_unused_connection() {
    let running = Running::with_limits(Limits {
        connections: 3,
        ..Limits::default()
    });
    let mut clients: Vec<_> = (0..3).map(|_| running.connect()).collect();
    for client in &mut clients {
        client.write_all(GET.as_bytes()).expect("send");
        read_one(client);
        std::thread::sleep(Duration::from_millis(20));
    }
    // Used again, so the second is now the longest unused.
    clients[0].write_all(GET.as_bytes()).expect("send");
    read_one(&mut clients[0]);
    let mut new = running.connect();
    new.write_all(GET.as_bytes()).expect("send");
    assert!(read_one(&mut new).ends_with("<GET 0>"));
    assert_eq!(read_all(&mut clients[1]), "", "closed");
    drop(new);
    clients[0].write_all(GET.as_bytes()).expect("send");
    assert!(read_one(&mut clients[0]).ends_with("<GET 0>"), "kept");

    // With every connection in use, a client waits for its turn.
    drop(clients);
    let mut busy: Vec<_> = (0..6).map(|_| running.connect()).collect();
    for client in &mut busy {
        client
            .write_all(b"GET /slow HTTP/1.1\r\n\r\n")
            .expect("send");
    }
    for client in &mut busy {
        assert!(read_one(client).ends_with("<GET 0>"));
    }
    running.end();
}

#[test]
fn unused_slow_and_stalled_connections_end() {
    let running = Running::with_limits(Limits {
        head: Duration::from_millis(600),
        idle: Duration::from_millis(300),
        stall: Duration::from_millis(500),
        ..Limits::default()
    });
    let mut idle = running.connect();
    idle.write_all(GET.as_bytes()).expect("send");
    read_one(&mut idle);
    let started = Instant::now();
    assert_eq!(read_all(&mut idle), "");
    assert!(started.elapsed() < Duration::from_secs(5));

    // Each byte is in time, the head is not. Neither are empty lines without end.
    for (start, more) in [("GET / HTTP/1.1\r\nX: ", "a"), ("", "\r\n")] {
        let mut slow = running.connect();
        slow.write_all(start.as_bytes()).expect("send");
        let mut reading = slow.try_clone().expect("second handle");
        let reader = std::thread::spawn(move || {
            let mut out = [0; 13];
            reading.read_exact(&mut out).map(|()| out)
        });
        let started = Instant::now();
        while slow.write_all(more.as_bytes()).is_ok() {
            assert!(started.elapsed() < Duration::from_secs(10), "{start:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        let answer = reader.join().expect("reader");
        if !start.is_empty() {
            assert_eq!(&answer.expect("told why"), b"HTTP/1.1 408 ");
        }
    }

    let mut stalled = running.connect();
    stalled
        .write_all(b"POST / HTTP/1.1\r\nContent-Length: 9\r\n\r\nabc")
        .expect("send");
    let started = Instant::now();
    assert!(read_all(&mut stalled).contains("<bad body>"));
    assert!(started.elapsed() < Duration::from_secs(5));
    running.end();
}

#[test]
fn clients_that_vanish_and_handlers_that_panic_do_not_end_the_server() {
    let running = Running::start();
    for _ in 0..50 {
        // Closing with an answer unread resets the connection.
        let _ = running.connect().write_all(GET.as_bytes());
    }
    assert_eq!(running.ask("GET /panic HTTP/1.1\r\n\r\n"), "");
    assert!(running.ask(GET).ends_with("<GET 0>"));
    running.end();
}

#[test]
fn a_server_that_stops_finishes_only_what_it_answers() {
    let running = Running::start();
    let waiting = running.connect();
    let mut asking = running.connect();
    asking.write_all(b"GET /slow HTTP/1.1\r\n\r\n").expect("send");
    std::thread::sleep(Duration::from_millis(100));
    let started = Instant::now();
    running.server.stop();
    running.thread.join().expect("server");
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(read_all(&mut asking).ends_with("<GET 0>"));
    drop(waiting);
}

/// More clients than places, each keeping its connection for as long as the answers allow it.
#[test]
fn no_request_is_lost_when_connections_are_scarce() {
    let running = Running::with_limits(Limits {
        connections: 4,
        ..Limits::default()
    });
    std::thread::scope(|scope| {
        for n in 0..16u64 {
            let running = &running;
            scope.spawn(move || {
                let mut random = Random(n + 1);
                let mut kept: Option<TcpStream> = None;
                for round in 0..60 {
                    let is_new = kept.is_none();
                    let mut client = kept.take().unwrap_or_else(|| running.connect());
                    let mut answer = Vec::new();
                    let mut part = [0; 512];
                    let sent = client.write_all(GET.as_bytes());
                    let ended = loop {
                        match client.read(&mut part) {
                            Ok(read) if read > 0 => answer.extend(&part[..read]),
                            other => break other.map(|_| ()),
                        }
                        if answer.ends_with(b"<GET 0>") {
                            break Ok(());
                        }
                    };
                    assert!(
                        answer.ends_with(b"<GET 0>"),
                        "{round}, new: {is_new}: {sent:?} {ended:?}"
                    );
                    if !String::from_utf8_lossy(&answer).contains("connection: close") {
                        kept = Some(client);
                    }
                    std::thread::sleep(Duration::from_micros(random.below(300) as u64));
                }
            });
        }
    });
    assert_eq!(running.handled.load(Ordering::SeqCst), 16 * 60);
    running.end();
}

/// Runs itself again with a low limit for open files.
#[cfg(unix)]
#[test]
fn too_many_open_files_do_not_end_the_server() {
    const INSIDE: &str = "ZN_TEST_FEW_FILES";
    if std::env::var_os(INSIDE).is_none() {
        let name = "http_server::tests::too_many_open_files_do_not_end_the_server";
        let status = std::process::Command::new("sh")
            .args(["-c", "ulimit -n 48 && exec \"$0\" --exact \"$1\" --nocapture"])
            .arg(std::env::current_exe().expect("test program"))
            .arg(name)
            .env(INSIDE, "1")
            .status()
            .expect("sh");
        assert!(status.success());
        return;
    }
    let running = Running::start();
    let mut clients = Vec::new();
    while let Ok(client) = TcpStream::connect(running.server.addr) {
        clients.push(client);
    }
    assert!(clients.len() > 5, "{}", clients.len());
    std::thread::sleep(Duration::from_millis(300));
    drop(clients);
    std::thread::sleep(Duration::from_millis(300));
    assert!(running.ask(GET).ends_with("<GET 0>"));
    running.end();
}

#[test]
fn dates_are_written_as_http_wants_them() {
    for (seconds, wanted) in [
        (0, "Thu, 01 Jan 1970 00:00:00 GMT"),
        (784_111_777, "Sun, 06 Nov 1994 08:49:37 GMT"),
        (951_782_400, "Tue, 29 Feb 2000 00:00:00 GMT"),
        (4_102_444_799, "Thu, 31 Dec 2099 23:59:59 GMT"),
    ] {
        assert_eq!(http_date(UNIX_EPOCH + Duration::from_secs(seconds)), wanted);
    }
}

struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % limit.max(1)
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len())]
    }

    /// A valid request, and the answer to it.
    fn request(&mut self) -> (Vec<u8>, String) {
        let method = self.pick(&["GET", "POST", "PUT", "DELETE", "OPTIONS", "HEAD"]);
        let size = [0, 1, 17, 5000][self.below(4)];
        let body: Vec<u8> = (0..size).map(|_| b"\r\nGET 0:1"[self.below(9)]).collect();
        let mut out = format!("{method} /{} HTTP/1.1\r\nHost: x\r\n", self.pick(&["", "a?b=c", "%20"]));
        for _ in 0..self.below(4) {
            out.push_str(self.pick(&["X-A: 1\r\n", "Accept:*/*\r\n", "X-B: a b\t c \r\n", "X-C:\r\n"]));
        }
        let mut out = out.into_bytes();
        if self.below(2) == 0 {
            out.extend(b"transfer-encoding: chunked\r\n\r\n");
            let mut rest = &body[..];
            while !rest.is_empty() {
                let (part, later) = rest.split_at(1 + self.below(rest.len()));
                out.extend(format!("{:x}\r\n", part.len()).bytes());
                out.extend(part);
                out.extend(b"\r\n");
                rest = later;
            }
            out.extend(b"0\r\n\r\n");
        } else {
            out.extend(format!("Content-Length: {size}\r\n\r\n").bytes());
            out.extend(&body);
        }
        let answer = match method {
            "HEAD" => String::new(),
            _ => format!("<{method} {size}>"),
        };
        (out, answer)
    }

    fn damage(&mut self, bytes: &mut Vec<u8>) {
        for _ in 0..=self.below(4) {
            let at = self.below(bytes.len() + 1);
            match self.below(6) {
                0 if at < bytes.len() => bytes[at] = self.below(256) as u8,
                1 if at < bytes.len() => drop(bytes.remove(at)),
                2 => bytes.truncate(at),
                3 => {
                    let to = (at + self.below(40)).min(bytes.len());
                    let part = bytes[at..to].to_vec();
                    let into = self.below(bytes.len() + 1);
                    bytes.splice(into..into, part);
                }
                _ => {
                    let part = self.pick(&[
                        "\r\n", "\n", "\r", "\0", " ", ":", "\r\n\r\n", "0\r\n\r\n", "\u{e9}",
                        "Content-Length: 3\r\n", "Transfer-Encoding: chunked\r\n", GET,
                        "Expect: 100-continue\r\n", "Connection: close\r\n", " HTTP/1.0\r\n",
                        "ffffffffffffffff\r\n", "-1", ";", ",",
                    ]);
                    bytes.splice(at..at, part.bytes());
                }
            }
        }
    }
}

/// The bodies of the answers in `bytes`, and how many were refusals. Panics if anything is left
/// over or an answer follows a refusal.
fn parse_answers(mut bytes: &[u8], is_head: &dyn Fn(usize) -> bool) -> (Vec<String>, usize) {
    let mut bodies = Vec::new();
    let mut refused = 0;
    while !bytes.is_empty() {
        assert_eq!(refused, 0, "something follows a refusal");
        let end = find(bytes, b"\r\n\r\n").expect("a whole head");
        let head = std::str::from_utf8(&bytes[..end]).expect("text");
        assert!(head.starts_with("HTTP/1."), "{head}");
        bytes = &bytes[end + 4..];
        if head.starts_with("HTTP/1.1 100 ") {
            continue;
        }
        let length = head.split("\r\ncontent-length: ").nth(1).expect("length");
        let length: usize = length.split('\r').next().unwrap().parse().expect("number");
        let length = if is_head(bodies.len()) { 0 } else { length };
        assert!(bytes.len() >= length, "a whole body");
        if length == 0 && !is_head(bodies.len()) {
            refused += 1;
        } else {
            bodies.push(String::from_utf8(bytes[..length].to_vec()).expect("text"));
        }
        bytes = &bytes[length..];
    }
    (bodies, refused)
}

/// Whole, joined and damaged requests, cut at random points. `ZN_FUZZ_SECS` lets it run longer.
#[test]
fn random_requests_get_one_answer_each() {
    let seconds = std::env::var("ZN_FUZZ_SECS").ok().and_then(|s| s.parse().ok());
    let until = Instant::now() + Duration::from_secs(seconds.unwrap_or(2));
    let seed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64;
    let threads: Vec<_> = (0..4u64)
        .map(|n| std::thread::spawn(move || fuzz(seed.wrapping_mul(2 * n + 1) | 1, until)))
        .collect();
    let rounds: usize = threads.into_iter().map(|t| t.join().expect("fuzz")).sum();
    println!("{rounds} connections");
}

fn fuzz(seed: u64, until: Instant) -> usize {
    let mut random = Random(seed);
    let running = Running::with_limits(Limits {
        head: Duration::from_millis(500),
        idle: Duration::from_millis(500),
        stall: Duration::from_millis(500),
        ..Limits::default()
    });
    let mut rounds = 0;
    while Instant::now() < until {
        rounds += 1;
        let state = random.0;
        let requests: Vec<_> = (0..=random.below(4)).map(|_| random.request()).collect();
        let mut bytes: Vec<u8> = requests.iter().flat_map(|(r, _)| r.clone()).collect();
        let is_damaged = random.below(3) > 0;
        if is_damaged {
            random.damage(&mut bytes);
        }
        let before = running.handled.load(Ordering::SeqCst);
        let mut client = running.connect();
        client.set_nodelay(true).expect("nodelay");
        let mut rest = &bytes[..];
        for _ in 0..random.below(4) {
            let (part, later) = rest.split_at(random.below(rest.len() + 1));
            if client.write_all(part).is_err() {
                break;
            }
            rest = later;
            if random.below(8) == 0 {
                std::thread::sleep(Duration::from_micros(300));
            }
        }
        let _ = client.write_all(rest);
        let _ = client.shutdown(Shutdown::Write);
        let started = Instant::now();
        let mut out = Vec::new();
        let was_reset = client.read_to_end(&mut out).is_err();
        let context = || format!("seed {state}: {}", String::from_utf8_lossy(&bytes));
        assert!(started.elapsed() < Duration::from_secs(10), "hangs, {}", context());
        let handled = running.handled.load(Ordering::SeqCst) - before;
        if is_damaged {
            // Damage can change a method, so only count: every request that was handed on has one
            // answer, and at most one refusal ends it.
            let heads = String::from_utf8_lossy(&out);
            let answers = heads.matches("\r\ndate: ").count();
            assert!(answers <= handled + 1, "{answers} for {handled}, {}", context());
            assert!(was_reset || answers >= handled, "{answers} for {handled}, {}", context());
            if !String::from_utf8_lossy(&bytes).contains("HEAD") && !was_reset {
                let (bodies, refused) = parse_answers(&out, &|_| false);
                assert_eq!(bodies.len(), handled, "{refused} refused, {}", context());
            }
        } else {
            assert_eq!(handled, requests.len(), "{}", context());
            let (bodies, refused) = parse_answers(&out, &|n| {
                requests.get(n).is_some_and(|(_, answer)| answer.is_empty())
            });
            assert_eq!(refused, 0, "{}", context());
            let wanted: Vec<_> = requests.iter().map(|(_, answer)| answer.clone()).collect();
            assert_eq!(bodies, wanted, "{}", context());
        }
    }
    running.end();
    rounds
}
