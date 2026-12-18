mod crypto;
mod electrum;
mod store;
mod wallet;

use electrum::ElectrumConfig;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::json;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use store::WalletPaths;
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};
use wallet::{
    BuildConsolidateRequest, BuildCpfpRequest, BuildRbfRequest, BuildTxRequest,
    CreateWalletRequest, FreezeRequest, ImportLabelsRequest, ImportWatchOnlyRequest,
    PsbtActionRequest, RestoreWalletRequest, RevealMnemonicRequest, SetLabelRequest, SyncRequest,
    UnlockRequest, WalletService,
};

const MAX_BODY_BYTES: usize = 256 * 1024;

fn json_response<T: Serialize>(status: u16, body: &T) -> Response<std::io::Cursor<Vec<u8>>> {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = Response::from_data(bytes).with_status_code(StatusCode(status));
    if let Ok(h) = Header::from_bytes("Content-Type", "application/json") {
        resp.add_header(h);
    }
    if let Ok(h) = Header::from_bytes("Cache-Control", "no-store") {
        resp.add_header(h);
    }
    resp
}

fn error_response(status: u16, msg: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    json_response(status, &json!({ "error": msg }))
}

fn read_json_body<T: DeserializeOwned>(req: &mut Request) -> Result<T, (u16, String)> {
    if let Some(len) = req.body_length() {
        if len > MAX_BODY_BYTES {
            return Err((413, "Request body is too large.".to_string()));
        }
    }
    let mut buf = Vec::new();
    let mut limited = req.as_reader().take((MAX_BODY_BYTES + 1) as u64);
    limited
        .read_to_end(&mut buf)
        .map_err(|e| (400, format!("Failed to read request body: {e}")))?;
    if buf.len() > MAX_BODY_BYTES {
        return Err((413, "Request body is too large.".to_string()));
    }
    if buf.is_empty() {
        return serde_json::from_slice(b"{}")
            .map_err(|e| (400, format!("Request body is required: {e}")));
    }
    serde_json::from_slice(&buf).map_err(|e| (400, format!("Invalid JSON payload: {e}")))
}

fn handle_request(service: &Arc<Mutex<WalletService>>, req: &mut Request) -> Response<std::io::Cursor<Vec<u8>>> {
    let raw_url = req.url().to_string();
    let (path, query) = raw_url.split_once('?').unwrap_or((&raw_url, ""));
    let method = req.method().clone();

    if method == Method::Get && path == "/health" {
        return json_response(200, &json!({ "ok": true }));
    }

    let mut svc = match service.lock() {
        Ok(guard) => guard,
        Err(_) => return error_response(500, "Wallet service lock poisoned."),
    };

    match (method, path) {
        (Method::Get, "/status") => match svc.status() {
            Ok(data) => json_response(200, &data),
            Err(e) => error_response(500, &e),
        },
        (Method::Get, "/fees") => json_response(200, &svc.fees()),
        (Method::Post, "/create") => match read_json_body::<CreateWalletRequest>(req) {
            Ok(body) => match svc.create_wallet(body) {
                Ok(data) => json_response(200, &data),
                Err(e) => error_response(400, &e),
            },
            Err((code, e)) => error_response(code, &e),
        },
        (Method::Post, "/restore") => match read_json_body::<RestoreWalletRequest>(req) {
            Ok(body) => match svc.restore_wallet(body) {
                Ok(data) => json_response(200, &data),
                Err(e) => error_response(400, &e),
            },
            Err((code, e)) => error_response(code, &e),
        },
        (Method::Post, "/import-watch-only") => match read_json_body::<ImportWatchOnlyRequest>(req) {
            Ok(body) => match svc.import_watch_only(body) {
                Ok(data) => json_response(200, &data),
                Err(e) => error_response(400, &e),
            },
            Err((code, e)) => error_response(code, &e),
        },
        (Method::Post, "/unlock") => match read_json_body::<UnlockRequest>(req) {
            Ok(body) => match svc.unlock(&body.passphrase) {
                Ok(data) => json_response(200, &data),
                Err(e) => {
                    let code = if e.contains("Incorrect") { 401 } else { 400 };
                    error_response(code, &e)
                }
            },
            Err((code, e)) => error_response(code, &e),
        },
        (Method::Post, "/lock") => match svc.lock() {
            Ok(data) => json_response(200, &data),
            Err(e) => error_response(400, &e),
        },
        (Method::Post, "/reveal-mnemonic") => match read_json_body::<RevealMnemonicRequest>(req) {
            Ok(body) => match svc.reveal_mnemonic(&body.passphrase) {
                Ok(data) => json_response(200, &data),
                Err(e) => {
                    let code = if e.contains("Incorrect") { 401 } else { 400 };
                    error_response(code, &e)
                }
            },
            Err((code, e)) => error_response(code, &e),
        },
        (Method::Delete, "/wallet") => match svc.delete_wallet() {
            Ok(data) => json_response(200, &data),
            Err(e) => {
                let code = if e.contains("locked") { 401 } else { 500 };
                error_response(code, &e)
            }
        },
        (Method::Post, "/sync") => match read_json_body::<SyncRequest>(req) {
            Ok(body) => match svc.sync(body.full_scan) {
                Ok(data) => json_response(200, &data),
                Err(e) => {
                    let code = if e.contains("Cannot reach") { 503 } else { 400 };
                    error_response(code, &e)
                }
            },
            Err((code, e)) => error_response(code, &e),
        },
        (Method::Get, "/addresses") => match svc.list_addresses() {
            Ok(data) => json_response(200, &data),
            Err(e) => error_response(400, &e),
        },
        (Method::Post, "/addresses/new") => {
            let force_new = query.split('&').any(|kv| kv == "force=1" || kv == "force=true");
            match svc.next_receive_address(force_new) {
                Ok(data) => json_response(200, &data),
                Err(e) => error_response(400, &e),
            }
        }
        (Method::Get, "/utxos") => match svc.list_utxos() {
            Ok(data) => json_response(200, &data),
            Err(e) => error_response(400, &e),
        },
        (Method::Post, "/utxos/freeze") => match read_json_body::<FreezeRequest>(req) {
            Ok(body) => match svc.set_utxo_freeze(body) {
                Ok(data) => json_response(200, &data),
                Err(e) => error_response(400, &e),
            },
            Err((code, e)) => error_response(code, &e),
        },
        (Method::Get, "/transactions") => match svc.list_transactions() {
            Ok(data) => json_response(200, &data),
            Err(e) => error_response(400, &e),
        },
        (Method::Post, "/tx/build") => match read_json_body::<BuildTxRequest>(req) {
            Ok(body) => match svc.build_tx(body) {
                Ok(data) => json_response(200, &data),
                Err(e) => error_response(400, &e),
            },
            Err((code, e)) => error_response(code, &e),
        },
        (Method::Post, "/tx/rbf") => match read_json_body::<BuildRbfRequest>(req) {
            Ok(body) => match svc.build_rbf(body) {
                Ok(data) => json_response(200, &data),
                Err(e) => error_response(400, &e),
            },
            Err((code, e)) => error_response(code, &e),
        },
        (Method::Post, "/tx/cpfp") => match read_json_body::<BuildCpfpRequest>(req) {
            Ok(body) => match svc.build_cpfp(body) {
                Ok(data) => json_response(200, &data),
                Err(e) => error_response(400, &e),
            },
            Err((code, e)) => error_response(code, &e),
        },
        (Method::Post, "/tx/consolidate") => match read_json_body::<BuildConsolidateRequest>(req) {
            Ok(body) => match svc.build_consolidate(body) {
                Ok(data) => json_response(200, &data),
                Err(e) => error_response(400, &e),
            },
            Err((code, e)) => error_response(code, &e),
        },
        (Method::Post, "/tx/broadcast") => match read_json_body::<PsbtActionRequest>(req) {
            Ok(body) => match svc.sign_and_broadcast(body) {
                Ok(data) => json_response(200, &data),
                Err(e) => {
                    let code = if e.contains("Cannot reach") { 503 } else { 400 };
                    error_response(code, &e)
                }
            },
            Err((code, e)) => error_response(code, &e),
        },
        (Method::Post, "/psbt/inspect") => match read_json_body::<PsbtActionRequest>(req) {
            Ok(body) => match svc.inspect_psbt(&body.psbt) {
                Ok(data) => json_response(200, &data),
                Err(e) => error_response(400, &e),
            },
            Err((code, e)) => error_response(code, &e),
        },
        (Method::Post, "/psbt/sign") => match read_json_body::<PsbtActionRequest>(req) {
            Ok(body) => match svc.sign_psbt(&body.psbt) {
                Ok((psbt_base64, finalized)) => json_response(
                    200,
                    &json!({ "psbt_base64": psbt_base64, "finalized": finalized }),
                ),
                Err(e) => error_response(400, &e),
            },
            Err((code, e)) => error_response(code, &e),
        },
        (Method::Get, "/labels") => match svc.export_labels() {
            Ok(data) => json_response(200, &data),
            Err(e) => error_response(400, &e),
        },
        (Method::Post, "/labels") => match read_json_body::<SetLabelRequest>(req) {
            Ok(body) => match svc.set_label(body) {
                Ok(data) => json_response(200, &data),
                Err(e) => error_response(400, &e),
            },
            Err((code, e)) => error_response(code, &e),
        },
        (Method::Post, "/labels/import") => match read_json_body::<ImportLabelsRequest>(req) {
            Ok(body) => match svc.import_labels(body.records) {
                Ok(imported) => json_response(200, &json!({ "imported": imported })),
                Err(e) => error_response(400, &e),
            },
            Err((code, e)) => error_response(code, &e),
        },
        _ => error_response(404, "Not found"),
    }
}

fn main() {
    let bind_addr =
        std::env::var("WALLET_BIND").unwrap_or_else(|_| "127.0.0.1:9334".to_string());
    let wallet_dir = std::env::var("WALLET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/settings/wallet"));
    let electrum = ElectrumConfig::from_env();
    let service = Arc::new(Mutex::new(WalletService::new(
        WalletPaths::new(wallet_dir),
        electrum,
    )));

    let server = Server::http(&bind_addr).unwrap_or_else(|e| {
        eprintln!("rbitcoin-wallet: failed to bind {bind_addr}: {e}");
        std::process::exit(1);
    });
    eprintln!("rbitcoin-wallet listening on {bind_addr}");

    for mut req in server.incoming_requests() {
        let resp = handle_request(&service, &mut req);
        let _ = req.respond(resp);
    }
}
