use std::time::{Duration, SystemTime, UNIX_EPOCH};
use mtproto::api::{decode_config, help_get_config, ApiCredentials, ClientInfo};
use mtproto::connection::Connection;
use mtproto::rpc::{RpcEvent, RpcResult};
use mtproto::telegram::{production_keys, PRODUCTION_DCS};
use rand::rngs::OsRng;

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64
}

fn main() -> std::io::Result<()> {
    let mut rng = OsRng;
    let (mut connection, authorization) = Connection::connect(
        PRODUCTION_DCS[1],
        &production_keys(),
        Duration::from_secs(15),
        now_ms(),
        &mut rng,
    )?;
    println!("authorization complete: key_id={} salt={}", hex::encode(authorization.id), authorization.server_salt);

    let credentials = ApiCredentials::from_build_env();
    let get_config = help_get_config(credentials.as_ref(), &ClientInfo::default());
    let request_id = connection.invoke(&get_config, now_ms(), &mut rng)?;
    println!("help.getConfig sent: msg_id={request_id}");
    for _ in 0..20 {
        match connection.poll(now_ms(), &mut rng) {
            Ok(Some((_, events))) => {
                for event in events {
                    if let RpcEvent::Response { request_message_id, result } = event {
                        if request_message_id == request_id {
                            match result {
                                RpcResult::Body(body) => {
                                    let config = decode_config(&body).map_err(|error| std::io::Error::other(format!("{error:?}")))?;
                                    let options = config.field("dc_options").and_then(|value| value.as_vector()).map_or(0, |value| value.len());
                                    println!("help.getConfig decoded: {} bytes, {} DC options", body.len(), options);
                                    return Ok(());
                                }
                                RpcResult::Error { code, message } => {
                                    if code == 400 && message == "CONNECTION_NOT_INITED" {
                                        println!("encrypted RPC verified; initConnection credentials required for config");
                                        return Ok(());
                                    }
                                    return Err(std::io::Error::new(std::io::ErrorKind::Other, format!("RPC {code}: {message}")));
                                }
                            }
                        }
                    }
                }
            }
            Ok(None) => return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "connection closed")),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock || error.kind() == std::io::ErrorKind::TimedOut => {}
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "help.getConfig did not complete"))
}
