//! Issue #7 mailbox layouts, pinned against SuperSS, K4T and PacketDoc as cited on each type.

use pangya_protocol::{
    CompatibilityProfile, RETAIL_MAIL_RECORD_BYTES, RetailItemStatusChange, RetailItemStatusUpdate,
    RetailMailDeleteRequest, RetailMailItem, RetailMailRead, RetailMailRecord,
    RetailMailSendRequest, RetailMailbox, RetailMailboxPage, RetailUnreadMail, ServiceKind,
    decode_packet_payload, encode_packet_payload,
};

const PROFILE: CompatibilityProfile = CompatibilityProfile::US_852;

fn record() -> RetailMailRecord {
    RetailMailRecord {
        mail_id: 9,
        sender: b"Sender".to_vec(),
        message: vec![b'm'; 200],
        visit_count: 2,
        read: true,
        attachment_count: 1,
        first_attachment: Some(RetailMailItem {
            item_type_id: 0x1a00_0001,
            quantity: 3,
        }),
    }
}

#[test]
fn mailbox_row_is_the_196_byte_superss_record() {
    let bytes = encode_packet_payload(
        &RetailUnreadMail {
            mails: vec![record()],
        },
        &PROFILE,
    )
    .expect("0210")
    .as_slice()
    .to_vec();
    assert_eq!(RETAIL_MAIL_RECORD_BYTES, 196);
    assert_eq!(&bytes[..8], &[0, 0, 0, 0, 1, 0, 0, 0]);
    let row = &bytes[8..];
    assert_eq!(row.len(), 196);
    assert_eq!(&row[..4], &9_i32.to_le_bytes());
    assert!(row[4..34].starts_with(b"Sender\0"));
    assert_eq!(row[34 + 79], 0, "the 80-byte preview keeps a terminator");
    assert_eq!(&row[132..136], &2_i32.to_le_bytes(), "visit count");
    assert_eq!(row[136], 1, "read flag");
    assert_eq!(&row[137..141], &1_u32.to_le_bytes(), "attachment count");
    assert_eq!(
        &row[141..145],
        &(-1_i32).to_le_bytes(),
        "K4T writes -1 for the item id"
    );
    assert_eq!(&row[145..149], &0x1a00_0001_u32.to_le_bytes());
    assert_eq!(&row[150..154], &3_u32.to_le_bytes());
}

#[test]
fn mailbox_page_and_error_forms() {
    let page = encode_packet_payload(
        &RetailMailbox(RetailMailboxPage::Page {
            page: 2,
            total_pages: 3,
            mails: Vec::new(),
        }),
        &PROFILE,
    )
    .expect("0211");
    assert_eq!(
        page.as_slice(),
        &[0, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0]
    );
    let error = encode_packet_payload(
        &RetailMailbox(RetailMailboxPage::Error(0x0550_0200)),
        &PROFILE,
    )
    .expect("0211 error");
    assert_eq!(error.as_slice(), &0x0550_0200_u32.to_le_bytes());
}

#[test]
fn read_mail_carries_three_pstrings_and_the_items() {
    let bytes = encode_packet_payload(
        &RetailMailRead::Mail {
            mail_id: 5,
            sender: b"A".to_vec(),
            date: b"2026-12-04 10:00:00".to_vec(),
            message: b"hi".to_vec(),
            attachments: vec![RetailMailItem {
                item_type_id: 1,
                quantity: 1,
            }],
        },
        &PROFILE,
    )
    .expect("0212");
    let expected_len = 4 + 4 + (2 + 1) + (2 + 19) + (2 + 2) + 1 + 4 + 55;
    assert_eq!(bytes.as_slice().len(), expected_len);
}

#[test]
fn send_request_decodes_the_superss_layout() {
    let mut payload = Vec::new();
    payload.extend_from_slice(&1_u32.to_le_bytes());
    payload.extend_from_slice(&2_u32.to_le_bytes());
    payload.extend_from_slice(&3_u16.to_le_bytes());
    payload.extend_from_slice(b"Bob");
    payload.extend_from_slice(&0_u16.to_le_bytes());
    payload.extend_from_slice(&2_u16.to_le_bytes());
    payload.extend_from_slice(b"yo");
    payload.extend_from_slice(&500_u64.to_le_bytes());
    payload.push(1);
    payload.extend_from_slice(&77_u32.to_le_bytes());
    payload.extend_from_slice(&0x1000_0001_u32.to_le_bytes());
    payload.push(0);
    payload.extend_from_slice(&1_u32.to_le_bytes());
    payload.extend_from_slice(&[0; 42]);
    let request =
        decode_packet_payload::<RetailMailSendRequest>(&payload, &PROFILE, ServiceKind::Game)
            .expect("0145");
    assert_eq!((request.sender_uid, request.recipient_uid), (1, 2));
    assert_eq!(request.message, b"yo");
    assert_eq!(request.pang_cost, 500);
    assert_eq!(request.items.len(), 1);
    assert_eq!(request.items[0].inventory_id, 77);
    assert_eq!(request.items[0].item_type_id, 0x1000_0001);
}

#[test]
fn delete_request_is_count_ids_page() {
    let mut payload = 2_u32.to_le_bytes().to_vec();
    payload.extend_from_slice(&10_i32.to_le_bytes());
    payload.extend_from_slice(&11_i32.to_le_bytes());
    payload.extend_from_slice(&1_i32.to_le_bytes());
    let request =
        decode_packet_payload::<RetailMailDeleteRequest>(&payload, &PROFILE, ServiceKind::Game)
            .expect("0147");
    assert_eq!(request.mail_ids, vec![10, 11]);
    assert_eq!(request.page, 1);
    let too_many = 101_u32.to_le_bytes();
    assert!(
        decode_packet_payload::<RetailMailDeleteRequest>(&too_many, &PROFILE, ServiceKind::Game)
            .is_err()
    );
}

#[test]
fn item_status_update_matches_the_single_item_login_bonus_row() {
    let bytes = encode_packet_payload(
        &RetailItemStatusUpdate {
            unix_time: 7,
            items: vec![RetailItemStatusChange {
                item_type_id: 0x1a00_0001,
                inventory_slot: 42,
                quantity_before: 1,
                quantity_after: 4,
            }],
        },
        &PROFILE,
    )
    .expect("0216");
    let single = encode_packet_payload(
        &pangya_protocol::RetailLoginBonusItemGrant {
            status_date_unix_time: 7,
            item_id: 0x1a00_0001,
            inventory_slot: 42,
            quantity_old: 1,
            quantity_new: 4,
        },
        &PROFILE,
    )
    .expect("0216 single");
    assert_eq!(bytes.as_slice(), single.as_slice());
}
