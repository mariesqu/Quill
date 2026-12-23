//! Streaming behaviour of the HTTP providers against a server on 127.0.0.1.

use std::time::Duration;

use futures_util::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;

const HEAD: &str = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";

/// Await something that must happen. The timeout only bounds a failure.
async fn within<T>(what: &str, fut: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), fut)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

async fn listen() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    (listener, url)
}

fn provider(kind: &str, url: &str) -> Arc<dyn Provider> {
    build_provider(&Config {
        provider: kind.into(),
        model: "m".into(),
        base_url: Some(url.into()),
        ..Config::default()
    })
}

/// Read one request, headers and body, and return it in lower case.
async fn read_request(socket: &mut TcpStream) -> String {
    let mut request = Vec::new();
    loop {
        let n = socket.read_buf(&mut request).await.unwrap();
        assert_ne!(n, 0, "client closed before sending a request");
        let text = String::from_utf8_lossy(&request).to_lowercase();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head.split("content-length: ").nth(1).unwrap();
            let length: usize = length.lines().next().unwrap().parse().unwrap();
            if body.len() >= length {
                return text;
            }
        }
    }
}

async fn send_part(socket: &mut TcpStream, part: &[u8]) {
    let size = format!("{:x}\r\n", part.len());
    let framed = [size.as_bytes(), part, b"\r\n"].concat();
    socket.write_all(&framed).await.unwrap();
    socket.flush().await.unwrap();
}

/// The text of a stream and the error it ended with, if any. Nothing may
/// follow an error.
async fn collect(mut stream: ChunkStream) -> (String, Option<String>) {
    let mut text = String::new();
    while let Some(item) = within("the next chunk", stream.next()).await {
        match item {
            Ok(chunk) => text.push_str(&chunk),
            Err(e) => {
                assert!(stream.next().await.is_none(), "an error ends the stream");
                return (text, Some(e));
            }
        }
    }
    (text, None)
}

/// Serve `parts` as separate reads of one response body that ends cleanly.
async fn run(kind: &str, parts: &[&[u8]]) -> (String, Option<String>) {
    let (listener, url) = listen().await;
    let parts: Vec<Vec<u8>> = parts.iter().map(|p| p.to_vec()).collect();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_request(&mut socket).await;
        socket.write_all(HEAD.as_bytes()).await.unwrap();
        for part in parts {
            send_part(&mut socket, &part).await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        socket.write_all(b"0\r\n\r\n").await.unwrap();
    });
    let stream = provider(kind, &url).stream_completion("s", "u").await;
    collect(stream.unwrap()).await
}

async fn openai(body: &str) -> (String, Option<String>) {
    run("generic", &[body.as_bytes()]).await
}

async fn ollama(body: &str) -> (String, Option<String>) {
    run("ollama", &[body.as_bytes()]).await
}

fn complete(text: &str) -> (String, Option<String>) {
    (text.into(), None)
}

fn failed(text: &str, error: &str) -> (String, Option<String>) {
    (text.into(), Some(error.into()))
}

const HI: &str =
    "data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"},\"finish_reason\":null}]}\n\n";
const CLOSED: &str = "The answer was cut off: the connection closed before the model finished.";
const LENGTH: &str = "The answer was cut off: the model reached its length limit.";

fn finish(reason: &str) -> String {
    format!("data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"{reason}\"}}]}}\n\n")
}

// ── Address ───────────────────────────────────────────────────────────────

/// Nothing is sent here: these are the real servers.
#[test]
fn without_an_address_each_provider_uses_its_own() {
    for base_url in [None, Some(" ".to_string())] {
        let cfg = |provider: &str| Config {
            provider: provider.into(),
            api_key: Some("key".into()),
            base_url: base_url.clone(),
            ..Config::default()
        };
        // LM Studio on this computer, which is what Settings shows and saves
        // as "no address".
        let generic = generic::GenericProvider::new(&cfg("generic")).request("s", "u");
        let openai = openai::OpenAIProvider::new(&cfg("openai")).request("s", "u");
        let openrouter = openrouter::OpenRouterProvider::new(&cfg("openrouter")).request("s", "u");
        let ollama = ollama::OllamaProvider::new(&cfg("ollama")).request("s", "u");
        for (request, address, sends_key) in [
            (generic, "http://localhost:1234/v1/chat/completions", true),
            (openai, "https://api.openai.com/v1/chat/completions", true),
            (
                openrouter,
                "https://openrouter.ai/api/v1/chat/completions",
                true,
            ),
            (ollama, "http://localhost:11434/api/generate", false),
        ] {
            let request = request.build().unwrap();
            assert_eq!(request.url().as_str(), address);
            let key = request.headers().get("authorization");
            assert_eq!(key.is_some(), sends_key, "{address}");
        }
    }
}

#[tokio::test]
async fn an_address_in_the_configuration_is_used_by_every_provider() {
    for (kind, path) in [
        ("generic", "/v1/chat/completions"),
        ("some-other-name", "/v1/chat/completions"),
        ("openai", "/v1/chat/completions"),
        ("openrouter", "/v1/chat/completions"),
        ("ollama", "/v1/api/generate"),
    ] {
        let (listener, url) = listen().await;
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await
        });
        let provider = provider(kind, &format!("{url}/v1/"));
        let asking =
            tokio::spawn(async move { provider.stream_completion("s", "u").await.is_ok() });
        let request = within("the request", server).await.unwrap();
        asking.abort();
        let line = request.lines().next().unwrap();
        assert_eq!(line, format!("post {path} http/1.1"), "{kind}");
    }
}

// ── Completion ────────────────────────────────────────────────────────────

#[tokio::test]
async fn openai_done_marker_completes() {
    let body = format!("{HI}data: [DONE]\n\n");
    assert_eq!(openai(&body).await, complete("Hi"));
}

#[tokio::test]
async fn openai_finish_reason_completes_without_done_marker() {
    assert_eq!(
        openai(&(HI.to_string() + &finish("stop"))).await,
        complete("Hi")
    );
}

#[tokio::test]
async fn openai_text_after_a_finish_reason_is_kept() {
    // Some compatible servers put a finish reason on every chunk.
    let chunk = HI.replace("null", "\"stop\"");
    assert_eq!(openai(&(chunk.clone() + &chunk)).await, complete("HiHi"));
}

#[tokio::test]
async fn openai_body_ending_early_is_cut_off() {
    assert_eq!(openai(HI).await, failed("Hi", CLOSED));
    assert_eq!(openai("").await, failed("", CLOSED));
    // Servers that send an empty reason mean "not finished".
    assert_eq!(
        openai(&HI.replace("null", "\"\"")).await,
        failed("Hi", CLOSED)
    );
}

#[tokio::test]
async fn openai_length_limit_is_reported() {
    let body = HI.to_string() + &finish("length") + "data: [DONE]\n\n";
    assert_eq!(openai(&body).await, failed("Hi", LENGTH));
}

#[tokio::test]
async fn openai_content_filter_is_reported() {
    let body = HI.to_string() + &finish("content_filter") + "data: [DONE]\n\n";
    assert_eq!(
        openai(&body).await,
        failed(
            "Hi",
            "The answer was cut off by the provider's content filter."
        )
    );
}

#[tokio::test]
async fn ollama_done_completes() {
    let body = "{\"response\":\"Hi\",\"done\":false}\n{\"response\":\"!\",\"done\":true,\"done_reason\":\"stop\"}\n";
    assert_eq!(ollama(body).await, complete("Hi!"));
}

#[tokio::test]
async fn ollama_body_ending_early_is_cut_off() {
    let body = "{\"response\":\"Hi\",\"done\":false}\n";
    assert_eq!(ollama(body).await, failed("Hi", CLOSED));
}

#[tokio::test]
async fn ollama_length_limit_is_reported() {
    let body = "{\"response\":\"Hi\",\"done\":false}\n{\"response\":\"\",\"done\":true,\"done_reason\":\"length\"}\n";
    assert_eq!(ollama(body).await, failed("Hi", LENGTH));
}

#[tokio::test]
async fn dropped_connection_is_cut_off() {
    for (kind, part) in [
        ("generic", HI),
        ("ollama", "{\"response\":\"Hi\",\"done\":false}\n"),
    ] {
        let (listener, url) = listen().await;
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            socket.write_all(HEAD.as_bytes()).await.unwrap();
            send_part(&mut socket, part.as_bytes()).await;
            // Closed here, without the final chunk.
        });
        let stream = provider(kind, &url).stream_completion("s", "u").await;
        let (text, error) = collect(stream.unwrap()).await;
        assert_eq!(text, "Hi");
        let error = error.expect("a dropped connection is an error");
        assert!(
            error.starts_with("The answer was cut off: the connection was lost ("),
            "{error}"
        );
    }
}

/// Limits for a server on this machine, short enough for a test. `headers` is
/// long, so a test that means another limit cannot run into it.
const SHORT: Limits = Limits {
    headers: Duration::from_secs(60),
    idle: Duration::from_millis(300),
    finished: Duration::from_millis(20),
};

/// What a server does after the response headers.
enum Step {
    Send(String),
    Pause(Duration),
    /// Close the connection without ending the body.
    Drop,
}
use Step::*;

/// The answer of an OpenAI-compatible server that follows `steps` and then
/// keeps the connection open without sending anything.
async fn openai_steps(limits: Limits, steps: Vec<Step>) -> (String, Option<String>) {
    let (listener, url) = listen().await;
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_request(&mut socket).await;
        socket.write_all(HEAD.as_bytes()).await.unwrap();
        for step in steps {
            match step {
                Send(part) => send_part(&mut socket, part.as_bytes()).await,
                Pause(time) => tokio::time::sleep(time).await,
                Drop => return None,
            }
        }
        Some(socket)
    });
    let request = openai_request(&url, serde_json::json!({}), None, &[]);
    let stream = openai_answer(request, limits).await;
    let result = collect(stream.unwrap()).await;
    drop(server.await.unwrap());
    result
}

/// A text chunk that carries a finish reason.
fn text_with_reason(text: &str) -> String {
    HI.replace("null", "\"stop\"").replace("Hi", text)
}

const SILENT: &str = "The answer was cut off: the provider sent nothing for too long.";

#[tokio::test]
async fn silent_server_is_cut_off_unless_the_answer_had_finished() {
    let hi = || Send(HI.into());
    let silent = openai_steps(SHORT, vec![hi()]).await;
    assert_eq!(silent, failed("Hi", SILENT));
    let finished = openai_steps(SHORT, vec![hi(), Send(finish("stop"))]).await;
    assert_eq!(finished, complete("Hi"));
}

#[tokio::test]
async fn a_finish_reason_without_text_shortens_the_wait() {
    let limits = Limits {
        idle: Duration::from_secs(60), // longer than `collect` waits
        ..SHORT
    };
    for text in [HI.to_string(), text_with_reason("Hi")] {
        let steps = vec![Send(text), Send(finish("stop"))];
        assert_eq!(openai_steps(limits, steps).await, complete("Hi"));
    }
}

/// Some compatible servers put a finish reason on every chunk, so one that
/// comes with text says nothing about the next pause.
#[tokio::test]
async fn a_finish_reason_with_text_does_not_shorten_the_wait() {
    let limits = Limits {
        idle: Duration::from_secs(60),
        ..SHORT
    };
    let pause = || Pause(SHORT.finished * 10);
    let steps = vec![
        // The first chunk often carries the role and no text.
        Send(text_with_reason("")),
        pause(),
        Send(text_with_reason("Hel")),
        pause(),
        Send(text_with_reason("lo")),
        pause(),
        Send("data: [DONE]\n\n".into()),
    ];
    assert_eq!(openai_steps(limits, steps).await, complete("Hello"));
}

#[tokio::test]
async fn text_after_a_finish_reason_ends_the_short_wait() {
    let steps = vec![
        Send(HI.into()),
        Send(finish("stop") + HI),
        Pause(SHORT.finished * 5),
        Send(HI.into()),
    ];
    assert_eq!(openai_steps(SHORT, steps).await, failed("HiHiHi", SILENT));
}

#[tokio::test]
async fn silence_after_reasons_on_every_chunk_is_cut_off() {
    for chunks in [&["Hi"][..], &["He", "llo"]] {
        let steps = chunks.iter().map(|t| Send(text_with_reason(t))).collect();
        assert_eq!(
            openai_steps(SHORT, steps).await,
            failed(&chunks.concat(), SILENT)
        );
    }
}

/// The server sent text without a reason before, so for this one it means
/// something.
#[tokio::test]
async fn silence_after_a_reason_on_the_last_chunk_only_is_complete() {
    let steps = vec![Send(HI.into()), Send(text_with_reason("!"))];
    assert_eq!(openai_steps(SHORT, steps).await, complete("Hi!"));
    // Text after a reason proves that this server's reasons mean nothing.
    let steps = vec![
        Send(HI.into()),
        Send(text_with_reason("!")),
        Send(text_with_reason("?")),
    ];
    assert_eq!(openai_steps(SHORT, steps).await, failed("Hi!?", SILENT));
}

#[tokio::test]
async fn connection_lost_between_chunks_with_reasons_is_cut_off() {
    let steps = vec![Send(text_with_reason("Hi")), Drop];
    let (text, error) = openai_steps(SHORT, steps).await;
    assert_eq!(text, "Hi");
    let error = error.expect("a lost connection is an error");
    assert!(
        error.starts_with("The answer was cut off: the connection was lost ("),
        "{error}"
    );
    let steps = vec![Send(HI.into()), Send(finish("stop")), Drop];
    assert_eq!(openai_steps(SHORT, steps).await, complete("Hi"));
}

// ── Response headers ──────────────────────────────────────────────────────

/// Ask the `kind` of provider for an answer, with `limits`.
async fn ask(kind: &str, url: &str, limits: Limits) -> Result<ChunkStream, String> {
    if kind == "ollama" {
        let cfg = Config {
            base_url: Some(url.into()),
            ..Config::default()
        };
        let provider = ollama::with_limits(&cfg, limits);
        return provider.stream_completion("s", "u").await;
    }
    let request = openai_request(url, serde_json::json!({}), None, &[]);
    openai_answer(request, limits).await
}

#[tokio::test]
async fn a_server_that_never_answers_is_an_error() {
    let limits = Limits {
        headers: Duration::from_millis(50),
        ..SHORT
    };
    for kind in ["generic", "ollama"] {
        let (listener, url) = listen().await;
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            let closed = socket.read(&mut [0; 16]).await;
            assert!(matches!(closed, Ok(0) | Err(_)), "{closed:?}");
        });
        let answer = within("the header limit", ask(kind, &url, limits)).await;
        assert_eq!(
            answer.err().as_deref(),
            Some(
                "The provider accepted the request but did not start to answer within 50ms. \
                 It may be overloaded or still loading the model — try again."
            ),
            "{kind}"
        );
        within("the server to see the close", server).await.unwrap();
    }
}

#[tokio::test]
async fn an_error_response_whose_body_stalls_is_still_reported() {
    for (kind, expected) in [
        ("openai", "(HTTP 503)"),
        ("ollama", "Ollama error (HTTP 503): model is lo"),
    ] {
        let (listener, url) = listen().await;
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            let head = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 100\r\n\r\n";
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(b"model is lo").await.unwrap();
            // The rest never comes, and the connection stays open.
            std::future::pending::<()>().await;
        });
        let limits = Limits {
            finished: Duration::from_millis(300),
            ..SHORT
        };
        let result = within("the error", ask(kind, &url, limits)).await;
        let error = result.err().expect("an error status is an error");
        assert!(error.contains(expected), "{kind}: {error}");
    }
}

#[tokio::test]
async fn slow_headers_are_waited_for_and_can_be_cancelled() {
    for kind in ["generic", "ollama"] {
        let (listener, url) = listen().await;
        let (asked, on_asked) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            // Longer than the limits for a running answer.
            tokio::time::sleep(SHORT.idle * 2).await;
            asked.send(()).unwrap();
            let closed = socket.read(&mut [0; 16]).await;
            assert!(matches!(closed, Ok(0) | Err(_)), "{closed:?}");
        });
        tokio::select! {
            answer = ask(kind, &url, SHORT) => panic!("{:?}", answer.err()),
            asked = within("the request", on_asked) => asked.unwrap(),
        }
        // The request was dropped here, as the engine does on Cancel.
        within("the server to see the close", server).await.unwrap();
    }
}

// ── Errors inside the stream ──────────────────────────────────────────────

#[tokio::test]
async fn openai_in_stream_error_is_surfaced() {
    for (error, message) in [
        (
            "{\"code\":502,\"message\":\"Provider overloaded\"}",
            "Provider overloaded",
        ),
        ("\"Model crashed\"", "Model crashed"),
        ("{\"code\":502}", "Unexpected error from provider"),
    ] {
        let body = format!(
            "{HI}data: {{\"error\":{error},\"choices\":[{{\"delta\":{{\"content\":\"\"}},\"finish_reason\":\"error\"}}]}}\n\ndata: [DONE]\n\n"
        );
        assert_eq!(openai(&body).await, failed("Hi", message));
    }
}

#[tokio::test]
async fn null_error_field_is_not_an_error() {
    let body = HI.replace("{\"choices\"", "{\"error\":null,\"choices\"") + "data: [DONE]\n\n";
    assert_eq!(openai(&body).await, complete("Hi"));
}

#[tokio::test]
async fn ollama_in_stream_error_is_surfaced() {
    let body = "{\"response\":\"Hi\",\"done\":false}\n{\"error\":\"model runner stopped\"}\n";
    assert_eq!(ollama(body).await, failed("Hi", "model runner stopped"));
}

// ── Line parsing ──────────────────────────────────────────────────────────

#[tokio::test]
async fn openai_data_without_a_space() {
    let body = format!("{HI}data: [DONE]\n\n").replace("data: ", "data:");
    assert_eq!(openai(&body).await, complete("Hi"));
}

#[tokio::test]
async fn openai_crlf_and_comment_lines() {
    let body =
        format!(": OPENROUTER PROCESSING\n\n{HI}: OPENROUTER PROCESSING\n\ndata: [DONE]\n\n");
    assert_eq!(openai(&body.replace('\n', "\r\n")).await, complete("Hi"));
}

#[tokio::test]
async fn final_line_without_a_newline() {
    let body = HI.to_string() + finish("stop").trim_end();
    assert_eq!(openai(&body).await, complete("Hi"));
    assert_eq!(
        openai(HI.replace("null", "\"stop\"").trim_end()).await,
        complete("Hi")
    );
    let body = "{\"response\":\"Hi\",\"done\":true}";
    assert_eq!(ollama(body).await, complete("Hi"));
}

#[tokio::test]
async fn multi_byte_characters_split_across_reads() {
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"né 日本 🎉\"}}]}\n\ndata: [DONE]\n\n";
    let bytes: Vec<&[u8]> = sse.as_bytes().chunks(1).collect();
    assert_eq!(run("generic", &bytes).await, complete("né 日本 🎉"));
    let json = "{\"response\":\"né 日本 🎉\",\"done\":false}\n{\"done\":true}\n";
    let bytes: Vec<&[u8]> = json.as_bytes().chunks(1).collect();
    assert_eq!(run("ollama", &bytes).await, complete("né 日本 🎉"));
}

// ── Connections ───────────────────────────────────────────────────────────

#[tokio::test]
async fn dropping_the_stream_closes_the_connection() {
    let (listener, url) = listen().await;
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_request(&mut socket).await;
        socket.write_all(HEAD.as_bytes()).await.unwrap();
        send_part(&mut socket, HI.as_bytes()).await;
        let closed = socket.read(&mut [0; 16]).await;
        assert!(matches!(closed, Ok(0) | Err(_)), "{closed:?}");
    });
    let mut stream = provider("generic", &url)
        .stream_completion("s", "u")
        .await
        .unwrap();
    assert_eq!(stream.next().await, Some(Ok("Hi".into())));
    drop(stream);
    within("the server to see the close", server).await.unwrap();
}

/// The end of the body often arrives after `[DONE]`. The answer must not wait
/// for it, yet the connection must be reusable once it has arrived.
#[tokio::test]
async fn connection_is_reused_after_a_completed_answer() {
    let (listener, url) = listen().await;
    let (answered, on_answered) = tokio::sync::oneshot::channel::<()>();
    let (freed, on_freed) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_request(&mut socket).await;
        socket.write_all(HEAD.as_bytes()).await.unwrap();
        send_part(&mut socket, format!("{HI}data: [DONE]\n\n").as_bytes()).await;
        on_answered.await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = socket.write_all(b"0\r\n\r\n").await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        freed.send(()).unwrap();
        tokio::select! {
            _ = listener.accept() => false,
            _ = read_request(&mut socket) => {
                socket.write_all(HEAD.as_bytes()).await.unwrap();
                send_part(&mut socket, b"data: [DONE]\n\n").await;
                true
            }
        }
    });
    let provider = provider("generic", &url);
    let first = provider.stream_completion("s", "u").await.unwrap();
    assert_eq!(collect(first).await, complete("Hi"));
    answered.send(()).unwrap();
    within("the first body to end", on_freed).await.unwrap();
    let second = tokio::spawn(async move { provider.stream_completion("s", "u").await.is_ok() });
    assert!(
        within("the second request", server).await.unwrap(),
        "the second request opened a new connection"
    );
    assert!(second.await.unwrap());
}

/// Whether a second request, sent `gap` after the first answer, reuses the
/// connection when idle ones are kept for `keep`.
async fn reuses_connection(keep: Duration, gap: Duration) -> bool {
    let (listener, url) = listen().await;
    let server = tokio::spawn(async move {
        const EMPTY: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
        let (mut first, _) = listener.accept().await.unwrap();
        read_request(&mut first).await;
        first.write_all(EMPTY).await.unwrap();
        let mut byte = [0; 1];
        // The first connection stays open and silent, as behind a router that
        // has forgotten it.
        tokio::select! {
            accepted = listener.accept() => {
                let (mut second, _) = accepted.unwrap();
                read_request(&mut second).await;
                second.write_all(EMPTY).await.unwrap();
                false
            }
            // Not `readable`, which may wake up without anything to read.
            next = first.read(&mut byte) => {
                if matches!(next, Ok(0) | Err(_)) {
                    let (mut second, _) = listener.accept().await.unwrap();
                    read_request(&mut second).await;
                    second.write_all(EMPTY).await.unwrap();
                    return false;
                }
                // Closing with a part of the request unread resets the connection,
                // and Windows then drops the answer as well.
                read_request(&mut first).await;
                first.write_all(EMPTY).await.unwrap();
                true
            }
        }
    });
    let client = http_client(keep);
    for pause in [gap, Duration::ZERO] {
        let answer = within("an answer", client.post(&url).body("x").send()).await;
        answer.unwrap().bytes().await.unwrap();
        tokio::time::sleep(pause).await;
    }
    server.await.unwrap()
}

#[tokio::test]
async fn idle_connections_are_not_kept_long_enough_to_be_dropped_silently() {
    let ms = Duration::from_millis;
    assert!(reuses_connection(ms(5_000), ms(20)).await);
    assert!(!reuses_connection(ms(20), ms(200)).await);
    // Azure's load balancers and outbound NAT forget a connection after four
    // minutes, others soon after.
    assert!(POOL_IDLE <= Duration::from_secs(120), "{POOL_IDLE:?}");
}
