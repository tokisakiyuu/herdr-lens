//! Typed requests to Herdr's local socket API for pane capture and review paste.

use std::{
    env,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    time::Duration,
};

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::Result;

pub struct Socket(PathBuf);

#[derive(Deserialize)]
struct Response<T> {
    result: Option<T>,
    error: Option<ResponseError>,
}

#[derive(Deserialize)]
struct ResponseError {
    message: String,
}

impl Socket {
    pub fn from_env() -> Option<Self> {
        env::var_os("HERDR_SOCKET_PATH")
            .filter(|path| !path.is_empty())
            .map(|path| Self(path.into()))
    }

    pub fn request<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T> {
        // Direct requests avoid spawning a CLI process. Bound I/O so an unresponsive
        // socket does not block opening the overlay or pasting a review indefinitely.
        let mut stream = UnixStream::connect(&self.0)?;
        let timeout = Some(Duration::from_secs(3));
        stream.set_read_timeout(timeout)?;
        stream.set_write_timeout(timeout)?;
        let mut request =
            serde_json::to_vec(&json!({ "id": "herdr-lens", "method": method, "params": params }))?;
        request.push(b'\n');
        stream.write_all(&request)?;
        let mut line = Vec::new();
        BufReader::new(stream).read_until(b'\n', &mut line)?;
        let response: Response<T> = serde_json::from_slice(&line)?;
        if let Some(error) = response.error {
            return Err(error.message.into());
        }
        response
            .result
            .ok_or_else(|| format!("Missing result from Herdr {method}").into())
    }
}
