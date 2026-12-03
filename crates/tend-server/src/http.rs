//! HTTP/1 socket I/O is multiplexed independently of the synchronous Store workers.
//! Each connection has one in-flight service call. Neither dispatch nor overload
//! replies wait for a worker, a request body or a writable socket.
use anyhow::Result;
use http_body_util::{BodyExt, Full, StreamBody, combinators::UnsyncBoxBody};
use hyper::{
    body::{Buf, Bytes, Frame, Incoming},
    header::CONTENT_LENGTH,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{
    convert::Infallible,
    io::{self, Read},
    net::{SocketAddr, TcpListener},
    sync::{Arc, OnceLock},
    time::Duration,
};
use tiny_http::{Header, Method, Response};
use tokio::{
    runtime::{Builder, Handle},
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
};
use tokio_io_timeout::TimeoutStream;
use tokio_stream::wrappers::ReceiverStream;

const CONNECTIONS: usize = 128;
const FOREGROUND_CONNECTIONS: usize = 96;
const IO_TIMEOUT: Duration = Duration::from_secs(30);
const CHUNK: usize = 32 * 1024;
type Body = UnsyncBoxBody<Bytes, io::Error>;
type Reply = hyper::Response<Body>;

pub struct Request {
    method: Method,
    url: String,
    headers: Vec<Header>,
    peer: SocketAddr,
    length: Option<usize>,
    reader: Reader,
    reply: oneshot::Sender<Reply>,
}

struct Reader {
    body: Incoming,
    chunk: Bytes,
    runtime: Handle,
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.chunk.is_empty() {
            let Some(frame) = self.runtime.block_on(self.body.frame()) else {
                return Ok(0);
            };
            if let Ok(bytes) = frame.map_err(io::Error::other)?.into_data() {
                self.chunk = bytes;
            }
        }
        let n = buf.len().min(self.chunk.len());
        self.chunk.copy_to_slice(&mut buf[..n]);
        Ok(n)
    }
}

fn full(data: impl Into<Bytes>) -> Body {
    Full::new(data.into())
        .map_err(|never| match never {})
        .boxed_unsync()
}

impl Request {
    pub fn method(&self) -> &Method {
        &self.method
    }
    pub fn url(&self) -> &str {
        &self.url
    }
    pub fn query(&self) -> &str {
        self.url.split_once('?').map_or("", |(_, q)| q)
    }
    pub fn headers(&self) -> &[Header] {
        &self.headers
    }
    pub fn remote_addr(&self) -> &SocketAddr {
        &self.peer
    }
    pub fn body_length(&self) -> Option<usize> {
        self.length
    }
    pub fn as_reader(&mut self) -> &mut dyn Read {
        &mut self.reader
    }

    pub fn reject(self, status: u16, message: &str) {
        let data = crate::api_error(status, message).1.to_string();
        let mut response = hyper::Response::builder().status(status);
        if status == 503 || status == 401 {
            response = response.header("connection", "close");
        }
        let response = response
            .header("content-type", "application/json")
            .header("cache-control", "no-store")
            .body(full(data))
            .expect("static HTTP error headers");
        let _ = self.reply.send(response);
    }

    pub fn respond<R: Read>(self, response: Response<R>) -> io::Result<()> {
        let status = response.status_code().0;
        let mut builder = hyper::Response::builder().status(status);
        for header in response.headers() {
            builder = builder.header(header.field.as_str().as_str(), header.value.as_str());
        }
        let length = response.data_length();
        if status != 204
            && let Some(n) = length
        {
            builder = builder.header(CONTENT_LENGTH, n);
        }
        let empty = self.method == Method::Head || matches!(status, 204 | 304) || length == Some(0);
        let (tx, rx) = mpsc::channel(1);
        let body = if empty {
            full(Bytes::new())
        } else {
            StreamBody::new(ReceiverStream::new(rx)).boxed_unsync()
        };
        self.reply
            .send(builder.body(body).map_err(io::Error::other)?)
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        if !empty {
            let mut reader = response.into_reader();
            let mut buf = [0; CHUNK];
            loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) => {
                        let _ = tx.blocking_send(Err(io::Error::new(e.kind(), e.to_string())));
                        return Err(e);
                    }
                };
                tx.blocking_send(Ok(Frame::data(Bytes::copy_from_slice(&buf[..n]))))
                    .map_err(|_| io::ErrorKind::BrokenPipe)?;
            }
        }
        Ok(())
    }
}

/// Keep some transport capacity available after foreground clients have identified
/// themselves, including while their keep-alive sockets await the next request.
pub struct Connection {
    foreground: Arc<Semaphore>,
    permit: OnceLock<OwnedSemaphorePermit>,
}

impl Connection {
    pub fn admit_foreground(&self) -> bool {
        if self.permit.get().is_some() {
            return true;
        }
        let Ok(permit) = self.foreground.clone().try_acquire_owned() else {
            return false;
        };
        let _ = self.permit.set(permit);
        true
    }
}

async fn receive(
    req: hyper::Request<Incoming>,
    peer: SocketAddr,
    connection: &Connection,
    dispatch: &impl Fn(Request, &Connection),
) -> Result<Reply, Infallible> {
    let (head, body) = req.into_parts();
    let headers: Result<Vec<_>, _> = head
        .headers
        .iter()
        .map(|(k, v)| Header::from_bytes(k.as_str(), v.as_bytes()))
        .collect();
    let (Ok(method), Ok(headers)) = (head.method.as_str().parse(), headers) else {
        return Ok(hyper::Response::builder()
            .status(400)
            .body(full(Bytes::new()))
            .unwrap());
    };
    let length = head
        .headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse().ok());
    let (reply, rx) = oneshot::channel();
    dispatch(
        Request {
            method,
            headers,
            peer,
            length,
            url: head.uri.to_string(),
            reader: Reader {
                body,
                chunk: Bytes::new(),
                runtime: Handle::current(),
            },
            reply,
        },
        connection,
    );
    Ok(rx.await.unwrap_or_else(|_| {
        hyper::Response::builder()
            .status(500)
            .body(full(Bytes::new()))
            .unwrap()
    }))
}

pub fn serve(
    listener: TcpListener,
    dispatch: impl Fn(Request, &Connection) + Send + Sync + 'static,
) -> Result<()> {
    listener.set_nonblocking(true)?;
    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let slots = Arc::new(Semaphore::new(CONNECTIONS));
        let dispatch = Arc::new(dispatch);
        let foreground = Arc::new(Semaphore::new(FOREGROUND_CONNECTIONS));
        loop {
            let (stream, peer) = listener.accept().await?;
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                // No request or class is known at the transport limit.
                drop(stream);
                continue;
            };
            let dispatch = Arc::clone(&dispatch);
            let connection = Connection {
                foreground: foreground.clone(),
                permit: OnceLock::new(),
            };
            tokio::spawn(async move {
                let _slot = slot;
                let mut stream = TimeoutStream::new(stream);
                stream.set_read_timeout(Some(IO_TIMEOUT));
                stream.set_write_timeout(Some(IO_TIMEOUT));
                let service = service_fn(|req| receive(req, peer, &connection, &*dispatch));
                let _ = http1::Builder::new()
                    .title_case_headers(true)
                    .timer(TokioTimer::new())
                    .header_read_timeout(IO_TIMEOUT)
                    .max_buf_size(32 * 1024)
                    .serve_connection(TokioIo::new(Box::pin(stream)), service)
                    .await;
            });
        }
    })
}
