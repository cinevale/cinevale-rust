//! The real network: a hyperswarm over our peeroxide fork, with the room's message cap and key firewall.

use std::net::SocketAddr;

use ed25519_dalek::SigningKey;
use libudx::UdxAsyncStream;
use peeroxide::{JoinOpts, KeyPair, SwarmConfig, SwarmConnection, SwarmHandle};
use peeroxide_dht::secret_stream::{SecretStreamError, SecretStreamReadHalf, SecretStreamWriteHalf};
use peeroxide_dht::secretstream::ABYTES;
use tokio::io::{ReadHalf, WriteHalf};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use zeroize::Zeroize;

use super::{KeyFirewall, Link, LinkError, LinkInfo, LinkReceiver, LinkSender, MAX_MESSAGE, Transport, TransportError};

/// Which DHT to meet peers through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dht {
    /// The public hyperswarm DHT, through its usual bootstrap nodes.
    Public,
    /// A private DHT on this machine, bootstrapped from these nodes (tests; no packet leaves 127.0.0.1).
    Loopback(Vec<SocketAddr>),
}

/// A swarm on [`Dht`] with one key pair. Owns the swarm's task: [`Transport::destroy`] stops it, and dropping the
/// transport without that aborts it.
pub struct PeeroxideTransport {
    handle: SwarmHandle,
    incoming: mpsc::Receiver<SwarmConnection>,
    task: Option<JoinHandle<()>>,
}

impl PeeroxideTransport {
    /// Starts a swarm as `key` (a room key pair) on `dht`, refusing the keys `firewall` refuses.
    ///
    /// # Errors
    /// [`TransportError::Network`] when the swarm can't start (no socket, no bootstrap reply).
    pub async fn spawn(key: &SigningKey, dht: Dht, firewall: Option<KeyFirewall>) -> Result<Self, TransportError> {
        let mut config = match dht {
            Dht::Public => SwarmConfig::with_public_bootstrap(),
            Dht::Loopback(bootstrap) => {
                let mut config = SwarmConfig::default();
                config.dht.dht.bootstrap = bootstrap.iter().map(ToString::to_string).collect();
                "127.0.0.1".clone_into(&mut config.dht.dht.host);
                config.dht.dht.port = 0;
                config.dht.dht.firewalled = false;
                config.dht.dht.ephemeral = Some(false);
                config
            }
        };
        let mut seed = key.to_bytes();
        config.key_pair = Some(KeyPair::from_seed(seed));
        seed.zeroize();
        // The cap counts the frame as sent: the message plus the cipher's tag and header.
        config.max_message_len = MAX_MESSAGE + ABYTES;
        config.firewall_keys = firewall;
        let (task, handle, incoming) = peeroxide::spawn(config)
            .await
            .map_err(|e| TransportError::Network(e.to_string()))?;
        Ok(Self {
            handle,
            incoming,
            task: Some(task),
        })
    }
}

impl Drop for PeeroxideTransport {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn network(e: &peeroxide::SwarmError) -> TransportError {
    match e {
        peeroxide::SwarmError::Destroyed | peeroxide::SwarmError::ChannelClosed => TransportError::Stopped,
        other => TransportError::Network(other.to_string()),
    }
}

impl Transport for PeeroxideTransport {
    type Sender = PeerSender;
    type Receiver = PeerReceiver;

    fn public_key(&self) -> [u8; 32] {
        self.handle.key_pair().public_key
    }

    async fn join(&self, topic: [u8; 32]) -> Result<(), TransportError> {
        self.handle
            .join(topic, JoinOpts::default())
            .await
            .map_err(|e| network(&e))
    }

    async fn leave(&self, topic: [u8; 32]) -> Result<(), TransportError> {
        self.handle.leave(topic).await.map_err(|e| network(&e))
    }

    async fn dial(&self, key: [u8; 32]) -> Result<(), TransportError> {
        self.handle.join_peer(key).await.map_err(|e| network(&e))
    }

    async fn accept(&mut self) -> Option<Link<Self>> {
        let conn = self.incoming.recv().await?;
        let stream = conn.peer.stream;
        let info = LinkInfo {
            remote_key: *stream.remote_public_key(),
            remote_addr: conn.peer.remote_addr,
            handshake_hash: *stream.handshake_hash(),
            initiator: conn.is_initiator,
        };
        let (read, write) = stream.into_split();
        Some(Link {
            info,
            sender: PeerSender(write),
            receiver: PeerReceiver(read),
        })
    }

    async fn destroy(&mut self) {
        // Destroy never fails: it only reports that the swarm is gone.
        let _ = self.handle.destroy().await;
        self.incoming.close();
        if let Some(task) = self.task.take() {
            // The swarm's own task ends once destroyed; a panic in it has nothing left to report to.
            let _ = task.await;
        }
    }
}

/// A peeroxide link's sending half.
pub struct PeerSender(SecretStreamWriteHalf<WriteHalf<UdxAsyncStream>>);

impl LinkSender for PeerSender {
    async fn send(&mut self, message: &[u8]) -> Result<(), LinkError> {
        if message.len() > MAX_MESSAGE {
            return Err(LinkError::TooLarge(message.len()));
        }
        self.0.write(message).await.map_err(|e| LinkError::Lost(e.to_string()))
    }

    async fn close(&mut self) {
        // A link that's already gone is closed too.
        let _ = self.0.shutdown().await;
    }
}

/// A peeroxide link's receiving half.
pub struct PeerReceiver(SecretStreamReadHalf<ReadHalf<UdxAsyncStream>>);

impl LinkReceiver for PeerReceiver {
    async fn recv(&mut self) -> Result<Option<Vec<u8>>, LinkError> {
        self.0.read().await.map_err(|e| match e {
            SecretStreamError::MessageTooLarge { len } => LinkError::TooLarge(len.saturating_sub(ABYTES)),
            other => LinkError::Lost(other.to_string()),
        })
    }
}
