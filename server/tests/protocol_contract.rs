//! Offline contract tests for the Cursor agent wire protocol.
//!
//! These tests build messages with the same prost types the server uses and
//! push them through the real server codecs. They never start Cursor, open a
//! socket, or touch the network.

use prost::Message;

use cursor_server::{
    api::cursor::bidi,
    cursor::protocol::{
        connect,
        proto::{agent::v1 as pb, aiserver::v1 as ai},
    },
};

fn injected_message(text: &str, message_id: &str, conversation_id: &str) -> pb::AgentClientMessage {
    pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::RunRequest(
            pb::AgentRunRequest {
                conversation_id: Some(conversation_id.into()),
                action: Some(pb::ConversationAction {
                    action: Some(pb::conversation_action::Action::UserMessageAction(
                        pb::UserMessageAction {
                            user_message: Some(pb::UserMessage {
                                text: text.into(),
                                message_id: message_id.into(),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                    )),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
    }
}

fn injected_fields(message: &pb::AgentClientMessage) -> (&str, &str, Option<&str>) {
    let Some(pb::agent_client_message::Message::RunRequest(request)) = &message.message else {
        panic!("expected run request");
    };
    let Some(pb::conversation_action::Action::UserMessageAction(action)) = request
        .action
        .as_ref()
        .and_then(|action| action.action.as_ref())
    else {
        panic!("expected user message action");
    };
    let user = action.user_message.as_ref().expect("user message");
    (
        user.text.as_str(),
        user.message_id.as_str(),
        request.conversation_id.as_deref(),
    )
}

fn bidi_request(payload: Vec<u8>) -> ai::BidiAppendRequest {
    ai::BidiAppendRequest {
        request_id: Some(ai::BidiRequestId {
            request_id: "contract-request".into(),
        }),
        append_seqno: 7,
        data: String::new(),
        data_binary: payload,
    }
}

fn push_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            break;
        }
        byte |= 0x80;
        out.push(byte);
    }
}

fn append_bytes_field(out: &mut Vec<u8>, field: u32, value: &[u8]) {
    push_varint(out, (u64::from(field) << 3) | 2);
    push_varint(out, value.len() as u64);
    out.extend_from_slice(value);
}

#[test]
fn run_request_round_trips_through_server_codecs() {
    let message = injected_message("message from client", "message-1", "conversation-1");

    let binary = bidi::decode(&bidi_request(message.encode_to_vec())).expect("binary append");
    assert_eq!(binary.seqno, 7);
    assert_eq!(
        injected_fields(&binary.message),
        ("message from client", "message-1", Some("conversation-1"))
    );

    let hex_request = ai::BidiAppendRequest {
        data: hex::encode(message.encode_to_vec()),
        data_binary: Vec::new(),
        ..bidi_request(Vec::new())
    };
    let decoded = bidi::decode(&hex_request).expect("hex append");
    assert_eq!(
        injected_fields(&decoded.message),
        ("message from client", "message-1", Some("conversation-1"))
    );

    let frame = connect::encode_message(&message).expect("connect frame");
    let framed: pb::AgentClientMessage = connect::decode_unary(&frame).expect("connect decode");
    assert_eq!(
        injected_fields(&framed),
        ("message from client", "message-1", Some("conversation-1"))
    );
}

#[test]
fn unknown_fields_and_oneof_variants_are_forward_compatible() {
    let known = injected_message("message from client", "message-1", "conversation-1");
    let mut payload = known.encode_to_vec();
    append_bytes_field(&mut payload, 20, b"future-client-message");
    let decoded = bidi::decode(&bidi_request(payload)).expect("known message with unknown field");
    assert_eq!(
        injected_fields(&decoded.message),
        ("message from client", "message-1", Some("conversation-1"))
    );

    let mut unknown_only = Vec::new();
    append_bytes_field(&mut unknown_only, 20, b"future-client-message");
    let decoded = bidi::decode(&bidi_request(unknown_only)).expect("unknown oneof arm");
    assert!(decoded.message.message.is_none());

    let mut inner = pb::InteractionUpdate {
        message: Some(pb::interaction_update::Message::TextDelta(
            pb::TextDeltaUpdate {
                text: "known arm".into(),
                is_server_notice: false,
            },
        )),
    }
    .encode_to_vec();
    append_bytes_field(&mut inner, 24, b"future-interaction-update");
    let mut outer = Vec::new();
    append_bytes_field(&mut outer, 1, &inner);
    let decoded = pb::AgentServerMessage::decode(outer.as_slice()).expect("known plus unknown arm");
    assert!(matches!(
        decoded.message,
        Some(pb::agent_server_message::Message::InteractionUpdate(_))
    ));

    let mut unknown_inner = Vec::new();
    append_bytes_field(&mut unknown_inner, 24, b"future-interaction-update");
    let mut unknown_outer = Vec::new();
    append_bytes_field(&mut unknown_outer, 1, &unknown_inner);
    let decoded =
        pb::AgentServerMessage::decode(unknown_outer.as_slice()).expect("unknown interaction arm");
    let Some(pb::agent_server_message::Message::InteractionUpdate(update)) = decoded.message else {
        panic!("expected interaction update");
    };
    assert!(update.message.is_none());
}
