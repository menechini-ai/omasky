//! Cliente do socket, usado pela CLI.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::protocol::{Request, Response};

async fn connect(sock: &Path) -> Result<UnixStream> {
    match UnixStream::connect(sock).await {
        Ok(s) => Ok(s),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            bail!("o daemon não está rodando; inicie com `omasky start`")
        }
        Err(e) => Err(e).with_context(|| format!("conectar em {}", sock.display())),
    }
}

pub async fn request(sock: &Path, req: &Request) -> Result<Response> {
    let stream = connect(sock).await?;
    let (read, mut write) = stream.into_split();
    let mut line = serde_json::to_vec(req)?;
    line.push(b'\n');
    write.write_all(&line).await?;
    let mut reply = String::new();
    BufReader::new(read).read_line(&mut reply).await?;
    if reply.is_empty() {
        bail!("o daemon fechou a conexão sem responder");
    }
    serde_json::from_str(reply.trim()).context("resposta inválida do daemon")
}

/// Solta a tecla de segurar para falar: envia `Stop` e, se o daemon recusar (a gravação ainda não
/// começou), repete até `attempts` vezes com `delay` entre elas. `None` se ele continuou recusando.
/// Sem daemon, é erro na primeira tentativa.
pub async fn release(sock: &Path, attempts: u32, delay: Duration) -> Result<Option<Response>> {
    const REQUEST_TIMEOUT: Duration = Duration::from_secs(1);
    for attempt in 0..attempts {
        if attempt > 0 {
            tokio::time::sleep(delay).await;
        }
        let resp = match tokio::time::timeout(REQUEST_TIMEOUT, request(sock, &Request::Stop)).await
        {
            Ok(r) => r?,
            Err(_) => bail!("o daemon não respondeu em 1 s"),
        };
        if matches!(resp, Response::Ok { .. }) {
            return Ok(Some(resp));
        }
    }
    Ok(None)
}

/// Imprime os eventos do daemon, um JSON por linha, até a conexão fechar.
pub async fn events(sock: &Path) -> Result<()> {
    let stream = connect(sock).await?;
    let (read, mut write) = stream.into_split();
    let mut line = serde_json::to_vec(&Request::Events)?;
    line.push(b'\n');
    write.write_all(&line).await?;
    let mut lines = BufReader::new(read).lines();
    while let Some(l) = lines.next_line().await? {
        println!("{l}");
    }
    Ok(())
}
