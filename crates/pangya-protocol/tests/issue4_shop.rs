//! Issue #4 shop wire layouts, pinned against the references cited on each type.

use pangya_protocol::{
    CompatibilityProfile, DecodePacket, EncodePacket, RETAIL_TICKET_REPORT_TYPE_ID,
    RetailCookieBalanceRequest, RetailGiftPurchaseRequest, RetailGiftPurchaseResponse,
    RetailInventorySlotAssign, RetailRareShopOpen, RetailRareShopOpened, RetailSlotAssignItem,
    ServiceKind, UserStatusRequest, UserStatusResponse, decode_packet_payload,
    encode_packet_payload,
};

const PROFILE: CompatibilityProfile = CompatibilityProfile::US_852;

fn encode<T: EncodePacket>(packet: &T) -> Vec<u8> {
    encode_packet_payload(packet, &PROFILE)
        .expect("encode")
        .as_slice()
        .to_vec()
}

#[test]
fn slot_assign_row_is_38_bytes_with_a_16_byte_balance_tail() {
    let bytes = encode(&RetailInventorySlotAssign {
        items: vec![RetailSlotAssignItem {
            item_type_id: 0x1000_0001,
            inventory_slot: 0x0102_0304,
            quantity_after: 3,
            rental_days: 0,
            time_flag: 0,
            ends_at: None,
        }],
        pang: 0x55,
        cookie: 0x66,
    });
    let mut expected = vec![1, 0];
    expected.extend_from_slice(&0x1000_0001_u32.to_le_bytes());
    expected.extend_from_slice(&0x0102_0304_u32.to_le_bytes());
    expected.extend_from_slice(&[0, 0, 0, 3, 0]);
    expected.extend_from_slice(&[0; 25]);
    expected.extend_from_slice(&0x55_u64.to_le_bytes());
    expected.extend_from_slice(&0x66_u64.to_le_bytes());
    assert_eq!(bytes, expected);
    assert_eq!(bytes.len(), 2 + 38 + 16);
}

#[test]
fn slot_assign_appends_the_ticket_report_tail() {
    let bytes = encode(&RetailInventorySlotAssign {
        items: vec![RetailSlotAssignItem {
            item_type_id: RETAIL_TICKET_REPORT_TYPE_ID,
            inventory_slot: 1,
            quantity_after: 1,
            rental_days: 0,
            time_flag: 0,
            ends_at: None,
        }],
        pang: 0,
        cookie: 0,
    });
    assert_eq!(bytes.len(), 2 + 38 + 20 + 16);
}

#[test]
fn slot_assign_refuses_an_empty_grant() {
    assert!(
        encode_packet_payload(
            &RetailInventorySlotAssign {
                items: Vec::new(),
                pang: 0,
                cookie: 0,
            },
            &PROFILE,
        )
        .is_err()
    );
}

#[test]
fn rare_shop_open_is_empty_and_answered_with_pangbox_words() {
    assert_eq!(RetailRareShopOpen::OPCODE, 0x0098);
    decode_packet_payload::<RetailRareShopOpen>(&[], &PROFILE, ServiceKind::Game)
        .expect("empty rare shop open");
    assert_eq!(RetailRareShopOpened::OPCODE, 0x010b);
    let mut expected = 50_i32.to_le_bytes().to_vec();
    expected.extend_from_slice(&[0; 8]);
    assert_eq!(encode(&RetailRareShopOpened::PANGBOX), expected);
}

#[test]
fn cookie_balance_request_is_empty() {
    assert_eq!(RetailCookieBalanceRequest::OPCODE, 0x003d);
    decode_packet_payload::<RetailCookieBalanceRequest>(&[], &PROFILE, ServiceKind::Game)
        .expect("empty cookie request");
}

#[test]
fn gift_request_decodes_the_superss_layout() {
    let mut payload = vec![0, 0];
    payload.extend_from_slice(&42_u32.to_le_bytes());
    payload.extend_from_slice(&2_u16.to_le_bytes());
    payload.extend_from_slice(b"hi");
    payload.push(0);
    payload.extend_from_slice(&1_u16.to_le_bytes());
    payload.extend_from_slice(&u32::MAX.to_le_bytes());
    payload.extend_from_slice(&0x1000_0001_u32.to_le_bytes());
    payload.extend_from_slice(&[0, 0, 0xff, 0xff]);
    payload.extend_from_slice(&1_u32.to_le_bytes());
    payload.extend_from_slice(&500_u32.to_le_bytes());
    payload.extend_from_slice(&0_u32.to_le_bytes());
    let gift =
        decode_packet_payload::<RetailGiftPurchaseRequest>(&payload, &PROFILE, ServiceKind::Game)
            .expect("gift");
    assert_eq!(gift.recipient_uid, 42);
    assert_eq!(gift.items.len(), 1);
    assert_eq!(gift.items[0].item_type_id, 0x1000_0001);
}

#[test]
fn gift_refusal_carries_status_and_both_balances() {
    assert_eq!(RetailGiftPurchaseResponse::OPCODE, 0x006a);
    let bytes = encode(&RetailGiftPurchaseResponse {
        status: RetailGiftPurchaseResponse::MAIL_DELIVERY_FAILED,
        pang: 9,
        cookie: 4,
    });
    let mut expected = 8_u32.to_le_bytes().to_vec();
    expected.extend_from_slice(&9_u64.to_le_bytes());
    expected.extend_from_slice(&4_u64.to_le_bytes());
    assert_eq!(bytes, expected);
}

#[test]
fn user_status_request_accepts_the_typed_name_form() {
    let request = decode_packet_payload::<UserStatusRequest>(
        &[0, 3, 0, b'b', b'o', b'b'],
        &PROFILE,
        ServiceKind::Game,
    )
    .expect("typed-name form");
    assert!(request.is_lookup());
    let other = decode_packet_payload::<UserStatusRequest>(&[7, 0, 0], &PROFILE, ServiceKind::Game)
        .expect("unknown discriminator is not malformed");
    assert!(!other.is_lookup());
}

#[test]
fn user_status_found_matches_the_k4t_gift_layout() {
    let bytes = encode(&UserStatusResponse::Found {
        user_id: 0x0a0b_0c0d,
        username: b"alice".to_vec(),
        nickname: b"Alice".to_vec(),
    });
    assert_eq!(bytes.len(), 274);
    assert_eq!(bytes[0], 0);
    assert_eq!(&bytes[1..5], &0x0a0b_0c0d_u32.to_le_bytes());
    assert!(bytes[5..27].starts_with(b"alice\0"));
    assert!(bytes[27..49].starts_with(b"Alice\0"));
    assert!(bytes[49..142].iter().all(|byte| *byte == 0));
    assert!(bytes[142..161].starts_with(b"alice@NT\0"));
    assert!(bytes[161..270].iter().all(|byte| *byte == 0));
    assert_eq!(&bytes[270..], &0x0a0b_0c0d_u32.to_le_bytes());
}

#[test]
fn user_status_found_truncates_names_that_exceed_the_fields() {
    let bytes = encode(&UserStatusResponse::Found {
        user_id: 1,
        username: b"a_login_name_of_thirty_two_chars".to_vec(),
        nickname: b"n".to_vec(),
    });
    assert_eq!(bytes.len(), 274);
    assert_eq!(bytes[26], 0, "login name keeps its terminator");
    assert_eq!(bytes[160], 0, "NT id keeps its terminator");
}
