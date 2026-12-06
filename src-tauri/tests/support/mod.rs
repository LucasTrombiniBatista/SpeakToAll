// Servidor HTTP falso para os testes de download: nenhum teste automatizado acessa a internet.
// Cada arquivo de teste usa uma parte diferente destas funções.
#![allow(dead_code)]

pub mod plugin_env;

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

/// Como o servidor responde a um caminho.
#[derive(Clone)]
pub enum Reply {
    /// 200 com o corpo em `chunks` pedaços e `pause` entre eles. `content_length: false` fecha a
    /// conexão no fim em vez de informar o tamanho (como um servidor com `Transfer-Encoding` raro).
    Body { body: Vec<u8>, content_length: bool, chunks: usize, pause: Duration },
    /// Só o status (ex.: 503).
    Status(u16),
    /// 302 para outro endereço.
    Redirect(String),
    /// Manda o começo do corpo e trava (para testar o cancelamento).
    Hang { announced: usize, partial: Vec<u8> },
}

impl Reply {
    pub fn json(text: &str) -> Reply {
        Reply::Body { body: text.as_bytes().to_vec(), content_length: true, chunks: 1, pause: Duration::ZERO }
    }

    pub fn file(body: &[u8], content_length: bool) -> Reply {
        Reply::Body { body: body.to_vec(), content_length, chunks: 4, pause: Duration::from_millis(60) }
    }
}

pub struct Fake {
    pub addr: SocketAddr,
    /// Caminhos pedidos, na ordem.
    pub hits: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn hits_of(&self, path: &str) -> usize {
        self.hits.lock().unwrap().iter().filter(|hit| *hit == path).count()
    }
}

/// Sobe o servidor numa porta livre. `route` decide a resposta de cada caminho.
pub fn serve(route: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(Mutex::new(Vec::new()));
    let route = Arc::new(route);
    let log = hits.clone();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (route, log) = (route.clone(), log.clone());
            thread::spawn(move || handle(stream, &*route, &log));
        }
    });
    Fake { addr, hits }
}

fn handle(mut stream: TcpStream, route: &dyn Fn(&str) -> Reply, log: &Mutex<Vec<String>>) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
    log.lock().unwrap().push(path.clone());
    let _ = respond(&mut stream, route(&path));
}

fn respond(stream: &mut TcpStream, reply: Reply) -> std::io::Result<()> {
    match reply {
        Reply::Redirect(location) => {
            write!(stream, "HTTP/1.1 302 Found
Location: {location}
Content-Length: 0
Connection: close

")
        }
        Reply::Status(code) => {
            write!(stream, "HTTP/1.1 {code} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        }
        Reply::Body { body, content_length, chunks, pause } => {
            if content_length {
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())?;
            } else {
                write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")?;
            }
            let size = body.len().div_ceil(chunks.max(1)).max(1);
            for piece in body.chunks(size) {
                stream.write_all(piece)?;
                stream.flush()?;
                thread::sleep(pause);
            }
            Ok(())
        }
        Reply::Hang { announced, partial } => {
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {announced}\r\nConnection: close\r\n\r\n")?;
            stream.write_all(&partial)?;
            stream.flush()?;
            thread::sleep(Duration::from_secs(30));
            Ok(())
        }
    }
}
