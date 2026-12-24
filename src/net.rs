use crate::error::{Error, Result, check};
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, ServerName, pem::PemObject},
};
use std::{fmt::Debug, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::TlsConnector;

pub trait Socket: AsyncRead + AsyncWrite + Send + Sync + Unpin + Debug {}
impl<T: AsyncRead + AsyncWrite + Send + Sync + Unpin + Debug> Socket for T {}
pub type Stream = Box<dyn Socket>;

pub struct Network {
    tls: TlsConnector,
    pub strict: bool,
    pub cpu: crate::cpu::Cpu,
}

pub fn tls_config(extra: Option<&str>) -> Result<ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if let Some(path) = extra {
        let certs = CertificateDer::pem_file_iter(path).map_err(|_| Error::Tls)?;
        for cert in certs {
            roots
                .add(cert.map_err(|_| Error::Tls)?)
                .map_err(|_| Error::Tls)?;
        }
    }
    check(!roots.is_empty(), "No trusted root certificates available")?;
    Ok(
        ClientConfig::builder_with_provider(
            Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
        )
        .with_safe_default_protocol_versions()
        .map_err(|_| Error::Tls)?
        .with_root_certificates(roots)
        .with_no_client_auth(),
    )
}

impl Network {
    pub fn new(strict: bool, extra: Option<&str>) -> Result<Self> {
        let config = tls_config(extra)?;
        Ok(Self {
            tls: TlsConnector::from(Arc::new(config)),
            strict,
            cpu: crate::cpu::Cpu::new(4),
        })
    }
    pub async fn open_stream(
        &self,
        host: &str,
        stream: TcpStream,
        implicit: bool,
    ) -> Result<Stream> {
        if implicit {
            self.upgrade(host, Box::new(stream)).await
        } else {
            Ok(Box::new(stream))
        }
    }
    pub async fn upgrade(&self, host: &str, stream: Stream) -> Result<Stream> {
        let name = ServerName::try_from(host.to_owned()).map_err(|_| Error::Tls)?;
        self.tls
            .connect(name, stream)
            .await
            .map(|s| Box::new(s) as Stream)
            .map_err(|_| Error::Tls)
    }
}

// A private route changes only TCP dialing. Always authenticate the
// original server name and never fall back to DNS on a failed dial.
pub async fn connect_tcp(
    host: &str,
    port: u16,
    connect_addr: Option<SocketAddr>,
) -> Result<TcpStream> {
    let stream = match connect_addr {
        Some(addr) => TcpStream::connect(addr).await,
        None => TcpStream::connect((host, port)).await,
    }
    .map_err(|_| Error::Connect)?;
    stream.set_nodelay(true).map_err(|_| Error::Connect)?;
    Ok(stream)
}

pub async fn timed<T>(millis: Option<u64>, task: impl Future<Output = Result<T>>) -> Result<T> {
    timeout(
        Duration::from_millis(millis.unwrap_or(20000).clamp(100, 120000)),
        task,
    )
    .await
    .map_err(|_| Error::Timeout)?
}
