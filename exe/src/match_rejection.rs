//! Codec for the simulator-only `MatchRejected` core message.
//!
//! RLBot Core needs a rejection reason when the simulator cannot start a
//! match. Ordinary clients must not receive this message.

use rlbot_flat::{
    flat,
    planus::{self, UnionOffset},
};

/// The `CoreMessage` union tag for `MatchRejected`.
///
/// The generated `rlbot_flat 0.7.1` schema has tags 1 through 10.
/// The backend adds this variant after `PingResponse`, so its tag is 11.
const MATCH_REJECTED_TAG: u8 = 11;

/// The maximum number of UTF-8 bytes that [`encode`] keeps from the reason.
///
/// The limit is well below the 65535-byte packet limit. It also keeps a
/// player-provided reason from causing a packet build failure.
pub const MAX_REASON_BYTES: usize = 4096;

/// Encode a `MatchRejected` core message.
///
/// The returned value is an unframed FlatBuffer payload. Send it with
/// `RLBotConnection::send_payload`, which adds the 2-byte length prefix.
/// Send it only to RLBot Core.
///
/// Reason text longer than [`MAX_REASON_BYTES`] is cut on a UTF-8 boundary.
pub fn encode(reason: &str) -> Vec<u8> {
    let reason = truncate_reason(reason);
    let mut builder = planus::Builder::new();

    // `rlbot_flat 0.7.1` does not generate the agreed `MatchRejected` table.
    // The generated `ConsoleCommand` table has the same wire layout:
    // one required string at field index 0. This call is only a typed
    // constructor for that layout. The result is tagged as message 11, so no
    // `ConsoleCommand` message and no `ConsoleCommand` tag are written.
    // A decoder for message 11 must read field index 0 as `reason`.
    let table = flat::ConsoleCommand::create(&mut builder, reason);
    let message = UnionOffset::new(MATCH_REJECTED_TAG, table.downcast());
    let packet = flat::CorePacket::create(&mut builder, message);

    builder.finish(packet, None).to_vec()
}

fn truncate_reason(reason: &str) -> &str {
    if reason.len() <= MAX_REASON_BYTES {
        return reason;
    }

    let mut end = MAX_REASON_BYTES;
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    &reason[..end]
}

#[cfg(test)]
mod tests {
    use rlbot_flat::{
        flat,
        planus::{self, SliceWithStartOffset, TableRead, TableReadUnion, errors::ErrorKind},
    };

    use super::{MAX_REASON_BYTES, encode};

    /// The agreed union tag. Use a literal so the encoder cannot hide a change.
    const EXPECTED_TAG: u8 = 11;

    struct MatchRejectedRef<'a>(flat::ConsoleCommandRef<'a>);

    impl<'a> TableReadUnion<'a> for MatchRejectedRef<'a> {
        fn from_buffer(
            buffer: SliceWithStartOffset<'a>,
            tag: u8,
            offset: usize,
        ) -> Result<Self, ErrorKind> {
            if tag != EXPECTED_TAG {
                return Err(ErrorKind::UnknownUnionTag { tag });
            }

            Ok(Self(
                <flat::ConsoleCommandRef<'a> as TableRead<'a>>::from_buffer(buffer, offset)?,
            ))
        }
    }

    /// Read the payload through the Planus safe table reader.
    fn decode_reason(payload: &[u8]) -> String {
        let root = SliceWithStartOffset {
            buffer: payload,
            offset_from_start: 0,
        };
        let packet = planus::table_reader::Table::from_buffer(root, 0).expect("root table");
        let rejected: MatchRejectedRef<'_> = packet
            .access_union_required(0, "CorePacket", "message")
            .expect("match rejected union");

        rejected.0.command().expect("reason").to_owned()
    }

    #[test]
    fn encode_writes_the_match_rejected_message() {
        let payload = encode("missing bot");

        assert!(payload.len() <= usize::from(u16::MAX));
        assert_eq!(decode_reason(&payload), "missing bot");
    }

    #[test]
    fn encode_keeps_an_empty_reason() {
        assert_eq!(decode_reason(&encode("")), "");
    }

    #[test]
    fn encode_truncates_a_long_reason() {
        let reason = "a".repeat(MAX_REASON_BYTES + 32);
        let payload = encode(&reason);
        let decoded = decode_reason(&payload);

        assert_eq!(decoded.len(), MAX_REASON_BYTES);
        assert!(reason.starts_with(decoded.as_str()));
        assert!(payload.len() <= usize::from(u16::MAX));
    }

    #[test]
    fn encode_truncates_on_a_utf8_boundary() {
        let reason = format!("a{}", "é".repeat(MAX_REASON_BYTES));
        let payload = encode(&reason);
        let decoded = decode_reason(&payload);

        assert_eq!(decoded.len(), MAX_REASON_BYTES - 1);
        assert!(reason.starts_with(decoded.as_str()));
        assert!(decoded.is_char_boundary(decoded.len()));
        assert!(payload.len() <= usize::from(u16::MAX));
    }
}
