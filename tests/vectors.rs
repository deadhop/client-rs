//! The shared vectors: generated from the JavaScript client, so every client agrees.

use deadhop_client::{
    leading_zero_bits, parse_config, parse_info, parse_invoice, ConfigError, Error, ErrorCode,
};
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("vectors.json")).unwrap()
}

fn cases(section: &str) -> Vec<Value> {
    let all = vectors()[section].as_array().unwrap().clone();
    assert!(!all.is_empty(), "no {section} vectors");
    all
}

#[test]
fn config() {
    for case in cases("config") {
        let name = case["name"].as_str().unwrap();
        let key = case["input"]["serverPubkey"].as_str().unwrap();
        let relays: Vec<&str> = case["input"]["relays"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r.as_str().unwrap())
            .collect();
        let got = parse_config(key, &relays);
        if case["ok"] == true {
            let config = got.unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(
                config.server_pubkey,
                case["serverPubkey"].as_str().unwrap(),
                "{name}"
            );
            assert_eq!(config.relays, relays, "{name}");
        } else {
            let e = got.expect_err(name);
            assert_eq!(e, ConfigError::InvalidConfig, "{name}");
            assert!(
                e.to_string().starts_with("Invalid deadhop service config"),
                "{name}"
            );
        }
    }
}

#[test]
fn invoice() {
    for case in cases("invoice") {
        let name = case["name"].as_str().unwrap();
        let got = parse_invoice(&case["value"]);
        if case["ok"] == true {
            let inv = got.unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(inv.id, case["value"]["id"].as_str().unwrap(), "{name}");
        } else {
            assert_eq!(got.expect_err(name).code, ErrorCode::BadResponse, "{name}");
        }
    }
}

#[test]
fn info() {
    for case in cases("info") {
        let name = case["name"].as_str().unwrap();
        let got = parse_info(&case["value"]);
        if case["ok"] == true {
            let info = got.unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(info.name, case["value"]["name"].as_str().unwrap(), "{name}");
        } else {
            assert_eq!(got.expect_err(name).code, ErrorCode::BadResponse, "{name}");
        }
    }
}

#[test]
fn errors() {
    for case in cases("errors") {
        let e = Error::from_rpc_error(&case["error"]);
        assert_eq!(
            e.code.as_str(),
            case["code"].as_str().unwrap(),
            "{}",
            case["error"]
        );
        assert_eq!(
            e.message,
            case["message"].as_str().unwrap(),
            "{}",
            case["error"]
        );
    }
}

#[test]
fn error_messages() {
    let all = vectors();
    let messages = all["error_messages"].as_object().unwrap();
    assert_eq!(messages.len(), ErrorCode::ALL.len());
    for (code, message) in messages {
        let code: ErrorCode = code.parse().unwrap();
        assert_eq!(
            Error::new(code).message,
            message.as_str().unwrap(),
            "{code}"
        );
        assert_eq!(
            Error::new(code).to_string(),
            message.as_str().unwrap(),
            "{code}"
        );
    }
}

#[test]
fn leading_zero_bits_vectors() {
    for case in cases("leading_zero_bits") {
        let hex = case["hex"].as_str().unwrap();
        assert_eq!(
            u64::from(leading_zero_bits(hex)),
            case["bits"].as_u64().unwrap(),
            "{hex}"
        );
    }
}
