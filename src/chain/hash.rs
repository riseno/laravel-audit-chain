//! The hash: SHA-256 of the event's fields but `hash`, as RFC 8785 canonical JSON (JCS), keyed by
//! their column names. `prev_hash` is one of them, so each event's hash covers the chain before
//! it. An auditor recomputes it from an exported JSON line: drop `hash`, canonicalize, hash.

use laravel::time::Timestamp;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{AuditEvent, Error};

/// The `prev_hash` of a chain's first event, and the hash of a head with none.
pub(crate) const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// The largest integer a JSON number keeps exactly, as RFC 8785 reads numbers as doubles.
const SAFE_INTEGER: u64 = (1 << 53) - 1;

/// The event's hash, from its fields as they're stored.
pub(crate) fn hash(event: &AuditEvent) -> laravel::Result<String> {
    let mut document = json!({
        "action": event.action,
        "actor_id": event.actor_id,
        "actor_type": event.actor_type,
        "created_at": event.created_at.strftime("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "details": event.details,
        "from_state": event.from_state,
        "id": event.id.to_string(),
        "organization_id": event.organization_id,
        "prev_hash": event.prev_hash,
        "seq": event.seq,
        "subject_id": event.subject_id,
        "subject_type": event.subject_type,
        "to_state": event.to_state,
    });
    // Only when there is one, so an event without a name hashes as it did before names.
    if let Some(name) = &event.actor_name {
        document["actor_name"] = json!(name);
    }
    let canonical =
        serde_json_canonicalizer::to_vec(&document).map_err(|error| Error::InvalidEvent {
            reason: format!("its fields aren't canonical JSON ({error})"),
            fix: "keep its details to plain JSON values".to_owned(),
        })?;
    Ok(Sha256::digest(canonical)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// An instant to the second, as events are recorded and hashed whatever the connection's time
/// precision keeps.
pub(crate) fn to_the_second(at: Timestamp) -> Timestamp {
    Timestamp::from_second(at.as_second()).expect("a second of a valid timestamp")
}

/// Where in `value` an integer is past ±(2^53 - 1), which canonical JSON can't hash exactly, as
/// `details.ids[2]`.
pub(crate) fn unsafe_integer(value: &Value, path: &str) -> Option<String> {
    match value {
        Value::Number(number) => {
            let safe = match (number.as_u64(), number.as_i64()) {
                (Some(n), _) => n <= SAFE_INTEGER,
                (None, Some(n)) => n.unsigned_abs() <= SAFE_INTEGER,
                // A float is a double already.
                (None, None) => true,
            };
            (!safe).then(|| path.to_owned())
        }
        Value::Array(items) => items
            .iter()
            .enumerate()
            .find_map(|(i, item)| unsafe_integer(item, &format!("{path}[{i}]"))),
        Value::Object(fields) => fields
            .iter()
            .find_map(|(key, field)| unsafe_integer(field, &format!("{path}.{key}"))),
        _ => None,
    }
}

/// Whether any text in `value`, keys too, has a NUL, which PostgreSQL can't store.
pub(crate) fn has_nul(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains('\0'),
        Value::Array(items) => items.iter().any(has_nul),
        Value::Object(fields) => fields
            .iter()
            .any(|(key, field)| key.contains('\0') || has_nul(field)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use laravel::str::Uuid;

    use super::*;

    fn event() -> AuditEvent {
        AuditEvent {
            id: "01890a5d-ac96-774b-bcce-b302099a8057"
                .parse::<Uuid>()
                .unwrap(),
            organization_id: 7,
            seq: Some(1),
            action: "request.approved".into(),
            actor_type: Some("user".into()),
            actor_id: Some("42".into()),
            actor_name: None,
            subject_type: Some("request".into()),
            subject_id: Some("r-1".into()),
            from_state: Some("pending".into()),
            to_state: Some("approved".into()),
            details: Some(json!({ "reason": "on call", "s": "héllo", "n": 1 })),
            prev_hash: Some(GENESIS.into()),
            hash: None,
            created_at: "2027-01-04T09:00:00Z".parse().unwrap(),
        }
    }

    #[test]
    fn matches_the_pinned_vector() {
        // Any change here breaks every stored chain: the scheme is part of the data.
        assert_eq!(
            hash(&event()).unwrap(),
            "5c37b32628064670de2a82466aa4ef87e9b3a104784a59e2ee70f6f98f0ee371"
        );
    }

    #[test]
    fn is_the_hex_sha256_of_the_canonical_row_without_its_hash() {
        let mut event = event();
        event.hash = Some("ignored".into());
        let canonical = concat!(
            r#"{"action":"request.approved","actor_id":"42","actor_type":"user","#,
            r#""created_at":"2027-01-04T09:00:00Z","details":{"n":1,"reason":"on call","s":"héllo"},"#,
            r#""from_state":"pending","id":"01890a5d-ac96-774b-bcce-b302099a8057","organization_id":7,"#,
            r#""prev_hash":"0000000000000000000000000000000000000000000000000000000000000000","seq":1,"#,
            r#""subject_id":"r-1","subject_type":"request","to_state":"approved"}"#
        );
        let expected: String = Sha256::digest(canonical.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(hash(&event).unwrap(), expected);
    }

    #[test]
    fn ignores_the_order_of_keys_in_details() {
        let mut reordered = event();
        reordered.details =
            serde_json::from_str(r#"{"s":"héllo","n":1,"reason":"on call"}"#).unwrap();
        assert_eq!(hash(&reordered).unwrap(), hash(&event()).unwrap());
    }

    #[test]
    fn writes_numbers_as_rfc_8785_does() {
        let with = |details: Value| {
            let mut event = event();
            event.details = Some(details);
            hash(&event).unwrap()
        };
        // A double and the same integer are one number...
        assert_eq!(with(json!({ "n": 1.0 })), with(json!({ "n": 1 })));
        assert_eq!(
            with(json!({ "n": 1e21 })),
            with(serde_json::from_str(r#"{"n":1000000000000000000000}"#).unwrap())
        );
        // ..which reads back the same from a database that keeps it as text or as a number.
        assert_eq!(
            with(serde_json::from_str(r#"{"n":-0.0}"#).unwrap()),
            with(json!({ "n": 0 }))
        );
        assert_ne!(with(json!({ "n": 1.5 })), with(json!({ "n": 1 })));
    }

    #[test]
    fn covers_every_field_but_the_hash() {
        let original = hash(&event()).unwrap();
        let changes: [fn(&mut AuditEvent); 14] = [
            |e| e.id = Uuid::nil(),
            |e| e.organization_id = 0,
            |e| e.seq = Some(2),
            |e| e.action = "request.denied".into(),
            |e| e.actor_type = Some("member".into()),
            |e| e.actor_id = None,
            |e| e.actor_name = Some("Dana".into()),
            |e| e.subject_type = None,
            |e| e.subject_id = Some("r-2".into()),
            |e| e.from_state = None,
            |e| e.to_state = Some("denied".into()),
            |e| e.details = None,
            |e| e.prev_hash = Some("f".repeat(64)),
            |e| e.created_at = "2027-01-04T09:00:01Z".parse().unwrap(),
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut changed = event();
            change(&mut changed);
            assert_ne!(hash(&changed).unwrap(), original, "change {i}");
        }
    }

    #[test]
    fn keeps_whole_seconds() {
        let at: Timestamp = "2027-01-04T09:00:00.987654Z".parse().unwrap();
        assert_eq!(to_the_second(at).to_string(), "2027-01-04T09:00:00Z");
        let before_1970: Timestamp = "1969-12-31T23:59:59Z".parse().unwrap();
        assert_eq!(to_the_second(before_1970), before_1970);
    }

    #[test]
    fn finds_integers_canonical_json_cant_keep() {
        let max = SAFE_INTEGER;
        assert_eq!(
            unsafe_integer(
                &json!({ "a": max, "b": -(max as i64), "c": 1e300 }),
                "details"
            ),
            None
        );
        assert_eq!(
            unsafe_integer(&json!({ "ids": [1, 2, max + 1] }), "details"),
            Some("details.ids[2]".to_owned())
        );
        assert_eq!(
            unsafe_integer(&json!([{ "n": -(max as i64) - 1 }]), "details"),
            Some("details[0].n".to_owned())
        );
        assert_eq!(
            unsafe_integer(&json!(u64::MAX), "details"),
            Some("details".to_owned())
        );
    }

    #[test]
    fn finds_a_nul_anywhere() {
        assert!(!has_nul(&json!({ "a": ["b", { "c": "d" }] })));
        assert!(has_nul(&json!({ "a": ["b", { "c": "d\u{0}" }] })));
        assert!(has_nul(&json!({ "a\u{0}": 1 })));
    }
}
