//! MTProto 2.0 cryptographic primitives and TL wire serialization.
//!
//! This crate deliberately contains no account login UI. It includes generated
//! Telegram schema metadata, initConnection, authorization, transport,
//! encrypted sessions, RPC correlation/retry, and a blocking driver.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

pub mod auth;
pub mod account;
pub mod api;
#[cfg(feature = "std")]
pub mod connection;
pub mod crypto;
pub mod dh;
pub mod plaintext;
pub mod pq;
pub mod rpc;
pub mod rsa;
pub mod schema;
pub mod session;
pub mod telegram;
pub mod tl;
pub mod transport;

pub use auth::{AuthorizationHandshake, AuthorizationKey, HandshakeStep};
pub use crypto::{Direction, IgeKeyIv};
pub use rpc::RpcClient;
pub use session::EncryptedSession;
pub use transport::IntermediateTransport;
