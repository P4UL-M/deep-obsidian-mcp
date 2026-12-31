//! Ephemeral OpenAI-compatible test endpoint. Only an explicit drain gets a
//! scripted reply. Every other request is still recorded and fails the test.

use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::mpsc::{self, Receiver, Sender},
    thread::{self, JoinHandle},
    time::Duration,
};

pub struct Model {
    pub url: String,
    stop: Sender<()>,
    calls: Receiver<Value>,
    worker: JoinHandle<()>,
}

impl Model {
    pub fn spawn(responses: Vec<String>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let (stop, closed) = mpsc::channel();
        let (requests, calls) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut replies = responses.into_iter();
            listener.set_nonblocking(true).unwrap();
            loop {
                match listener.accept() {
                    Ok((socket, _)) => {
                        socket.set_nonblocking(false).unwrap();
                        socket
                            .set_read_timeout(Some(Duration::from_secs(3)))
                            .unwrap();
                        socket
                            .set_write_timeout(Some(Duration::from_secs(3)))
                            .unwrap();
                        let delta = read_delta(&socket);
                        requests.send(delta).unwrap();
                        let content = replies.next().unwrap_or_default();
                        let body = json!({"choices":[{"message":{"role":"assistant", "content":content}}]});
                        respond(socket, &body.to_string());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        // Dropping the sender also stops the server on a test panic.
                        if closed.recv_timeout(Duration::from_millis(5))
                            != Err(mpsc::RecvTimeoutError::Timeout)
                        {
                            return;
                        }
                    }
                    Err(e) => panic!("test endpoint failed: {e}"),
                }
            }
        });
        Self {
            url,
            stop,
            calls,
            worker,
        }
    }

    #[allow(dead_code)]
    pub fn wait_for_delta(&self, speaker: &str, text: &str) {
        assert_eq!(
            self.calls.recv_timeout(Duration::from_secs(5)).unwrap(),
            json!({"speaker":speaker,"text":text})
        );
    }

    pub fn assert_delta(&self, speaker: &str, text: &str) {
        assert_eq!(
            self.calls.try_recv().unwrap(),
            json!({"speaker":speaker,"text":text})
        );
    }

    pub fn assert_idle(&self) {
        assert_eq!(
            self.calls.try_recv(),
            Err(mpsc::TryRecvError::Empty),
            "unexpected model request"
        );
    }

    pub fn close(self) {
        drop(self.stop);
        self.worker.join().unwrap();
        assert!(self.calls.into_iter().next().is_none());
    }
}

fn read_delta(socket: &TcpStream) -> Value {
    let mut reader = BufReader::new(socket.take(128 * 1024));
    let mut headers = reader.by_ref().lines().map(Result::unwrap);
    assert_eq!(
        headers.next().unwrap(),
        "POST /v1/chat/completions HTTP/1.1"
    );
    let mut length = None;
    for line in headers.take_while(|line| !line.is_empty()) {
        let (name, value) = line.split_once(':').unwrap();
        if name.eq_ignore_ascii_case("content-length") {
            length = Some(value.trim().parse::<usize>().unwrap());
        }
    }
    let length = length.unwrap();
    assert!(length <= 64 * 1024);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let request: Value = serde_json::from_slice(&body).unwrap();
    let messages = request["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1]["role"], "user");
    let (speaker, text) = messages[1]["content"]
        .as_str()
        .unwrap()
        .split_once(": 1. ")
        .unwrap();
    json!({"speaker":speaker,"text":text})
}

fn respond(mut socket: TcpStream, body: &str) {
    write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
}
