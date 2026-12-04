//! Issue #1 in-match action layouts, pinned against PacketDoc and the reference servers cited on
//! each type.

use pangya_protocol::{
    CompatibilityProfile, DecodePacket, RetailAimRotateRequest, RetailClubChangeAnnounce,
    RetailClubChangeRequest, RetailItemUseAnnounce, RetailItemUseRequest, RetailPauseAnnounce,
    RetailPauseRequest, RetailShotMeterInput, RetailShotPowerAnnounce, RetailShotPowerRequest,
    ServiceKind, decode_packet_payload, encode_packet_payload,
};

const PROFILE: CompatibilityProfile = CompatibilityProfile::US_852;

fn decodes<T: DecodePacket>(payload: &[u8]) -> bool {
    decode_packet_payload::<T>(payload, &PROFILE, ServiceKind::Game).is_ok()
}

#[test]
fn aim_is_one_finite_float() {
    let aim = decode_packet_payload::<RetailAimRotateRequest>(
        &1.25_f32.to_le_bytes(),
        &PROFILE,
        ServiceKind::Game,
    )
    .expect("aim");
    assert_eq!(aim.rotation, 1.25);
    assert!(!decodes::<RetailAimRotateRequest>(&f32::NAN.to_le_bytes()));
    assert!(!decodes::<RetailAimRotateRequest>(&[0; 3]));
    assert!(!decodes::<RetailAimRotateRequest>(&[0; 5]));
}

#[test]
fn meter_input_matches_the_us852_capture() {
    // Issue #1 capture: `0100000c43`, `020080a143`, `0300001c43`.
    for hex in [
        [1, 0, 0, 0x0c, 0x43],
        [2, 0, 0x80, 0xa1, 0x43],
        [3, 0, 0, 0x1c, 0x43],
    ] {
        assert!(decodes::<RetailShotMeterInput>(&hex));
    }
    let meter = decode_packet_payload::<RetailShotMeterInput>(
        &[1, 0, 0, 0x0c, 0x43],
        &PROFILE,
        ServiceKind::Game,
    )
    .expect("meter");
    assert_eq!((meter.sequence, meter.value), (1, 140.0));
    assert!(decodes::<RetailShotMeterInput>(&[0, 0, 0, 0, 0]));
    assert!(!decodes::<RetailShotMeterInput>(&[4, 0, 0, 0, 0]));
}

#[test]
fn power_and_club_are_closed_enums() {
    for level in 0..=2 {
        assert!(decodes::<RetailShotPowerRequest>(&[level]));
    }
    assert!(!decodes::<RetailShotPowerRequest>(&[3]));
    assert!(!decodes::<RetailShotPowerRequest>(&[0, 0]));
    for club in 0..=0x0d {
        assert!(decodes::<RetailClubChangeRequest>(&[club]));
    }
    assert!(!decodes::<RetailClubChangeRequest>(&[0x0e]));
}

#[test]
fn item_use_names_an_item() {
    assert!(decodes::<RetailItemUseRequest>(
        &0x1a00_0001_u32.to_le_bytes()
    ));
    assert!(!decodes::<RetailItemUseRequest>(&[0; 4]));
}

#[test]
fn pause_is_zero_or_one() {
    assert!(decodes::<RetailPauseRequest>(&[0]));
    assert!(decodes::<RetailPauseRequest>(&[1]));
    assert!(!decodes::<RetailPauseRequest>(&[2]));
}

#[test]
fn announcements_put_the_connection_where_each_reference_does() {
    assert_eq!(
        encode_packet_payload(
            &RetailShotPowerAnnounce {
                connection_id: 7,
                level: 2
            },
            &PROFILE
        )
        .expect("0058")
        .as_slice(),
        [7, 0, 0, 0, 2]
    );
    assert_eq!(
        encode_packet_payload(
            &RetailClubChangeAnnounce {
                connection_id: 7,
                club: 0x0d
            },
            &PROFILE
        )
        .expect("0059")
        .as_slice(),
        [7, 0, 0, 0, 0x0d]
    );
    // 0x005a puts the item first and the connection last.
    assert_eq!(
        encode_packet_payload(
            &RetailItemUseAnnounce {
                item_type_id: 0x1a00_0001,
                seed: 0x0102_0304,
                connection_id: 7
            },
            &PROFILE
        )
        .expect("005a")
        .as_slice(),
        [1, 0, 0, 0x1a, 4, 3, 2, 1, 7, 0, 0, 0]
    );
    assert_eq!(
        encode_packet_payload(
            &RetailPauseAnnounce {
                connection_id: 7,
                pause: true
            },
            &PROFILE
        )
        .expect("008b")
        .as_slice(),
        [7, 0, 0, 0, 1]
    );
}
