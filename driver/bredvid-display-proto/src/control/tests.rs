use super::*;
use alloc::vec::Vec;

#[test]
fn ioctl_codes_are_buffered_any_access_and_distinct() {
    assert_eq!(IOCTL_GET_INFO, 0x0022_2C00);
    for (i, a) in ALL_IOCTLS.iter().enumerate() {
        // METHOD_BUFFERED (0) and FILE_ANY_ACCESS (0) in the low and access bits.
        assert_eq!(a & 0b11, 0, "{a:#x}");
        assert_eq!((a >> 14) & 0b11, 0, "{a:#x}");
        assert_eq!(a >> 16, DEVICE_TYPE);
        for b in &ALL_IOCTLS[i + 1..] {
            assert_ne!(a, b);
        }
    }
    // Outside both foreign drivers' 0x900 ranges.
    assert!(ALL_IOCTLS.iter().all(|c| function_of(*c) >= 0xB00));
}

#[test]
fn add_request_round_trips_at_fixed_offsets() {
    let request = AddRequest {
        session_id: 0x6000_1234_5678_9ABC,
        width: 3840,
        height: 2160,
        refresh_mhz: 239_760,
        preferred_monitor_id: 7,
        flags: ADD_FLAG_EXACT_ID,
        max_luminance_nits: 800,
        max_frame_avg_nits: 400,
        min_luminance_millinits: 50,
    };
    let bytes = request.encode();
    assert_eq!(bytes.len(), AddRequest::SIZE);
    assert_eq!(bytes[0..8], 0x6000_1234_5678_9ABCu64.to_le_bytes());
    assert_eq!(bytes[16..20], 239_760u32.to_le_bytes());
    assert_eq!(bytes[20..24], 7u32.to_le_bytes());
    assert_eq!(bytes[24..28], 1u32.to_le_bytes());
    assert_eq!(bytes[40..48], [0; 8]);
    assert_eq!(AddRequest::decode(&bytes), Ok(request));
}

#[test]
fn add_request_refuses_bad_sizes_and_fields() {
    let good = AddRequest {
        session_id: 1,
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        preferred_monitor_id: 0,
        flags: 0,
        max_luminance_nits: 0,
        max_frame_avg_nits: 0,
        min_luminance_millinits: 0,
    };
    let bytes = good.encode();
    assert_eq!(
        AddRequest::decode(&bytes[..40]),
        Err(WireError::Size {
            expected: 48,
            got: 40
        })
    );
    let mut longer = Vec::from(&bytes[..]);
    longer.push(0);
    assert!(AddRequest::decode(&longer).is_err());
    let mut reserved = bytes;
    reserved[44] = 1;
    assert_eq!(
        AddRequest::decode(&reserved),
        Err(WireError::Invalid("reserved"))
    );
    for (bad, field) in [
        (
            AddRequest {
                session_id: 0,
                ..good
            },
            "session id",
        ),
        (AddRequest { width: 0, ..good }, "mode"),
        (
            AddRequest {
                refresh_mhz: 999,
                ..good
            },
            "mode",
        ),
        (
            AddRequest {
                refresh_mhz: 1_000_001,
                ..good
            },
            "mode",
        ),
        (
            AddRequest {
                preferred_monitor_id: 16,
                ..good
            },
            "monitor id",
        ),
        (AddRequest { flags: 2, ..good }, "flags"),
    ] {
        assert_eq!(
            AddRequest::decode(&bad.encode()),
            Err(WireError::Invalid(field))
        );
    }
    // 480 Hz is a mode the driver serves.
    assert!(
        AddRequest {
            refresh_mhz: 480_000,
            ..good
        }
        .validate()
        .is_ok()
    );
}

#[test]
fn replies_round_trip() {
    let info = InfoReply {
        magic: INFO_MAGIC,
        protocol_version: crate::PROTOCOL_VERSION,
        watchdog_timeout_ms: 10_000,
        max_monitors: 16,
        max_ring_slots: ring::MAX_SLOTS as u32,
        caps: CAP_HDR | CAP_UPDATE_MODES | CAP_NAMED_RING,
        driver_version: 0x0001_0000,
    };
    let bytes = info.encode();
    assert_eq!(&bytes[..4], b"BVDD");
    assert_eq!(InfoReply::decode(&bytes), Ok(info));
    assert!(info.compatible());
    assert!(
        !InfoReply {
            protocol_version: crate::PROTOCOL_VERSION + 1,
            ..info
        }
        .compatible()
    );
    let mut foreign = bytes;
    foreign[0] = b'P';
    assert_eq!(
        InfoReply::decode(&foreign),
        Err(WireError::Invalid("driver magic"))
    );

    let add = AddReply {
        adapter_luid_low: 0x1234_5678,
        adapter_luid_high: -2,
        target_id: 262,
        monitor_id: 3,
    };
    let bytes = add.encode();
    assert_eq!(bytes[4..8], (-2i32).to_le_bytes());
    assert_eq!(
        bytes[16..32],
        [0; 16],
        "reserved, the old WUDFHost pid included"
    );
    assert_eq!(AddReply::decode(&bytes), Ok(add));
    assert!(
        AddReply::decode(
            &AddReply {
                target_id: 0,
                ..add
            }
            .encode()
        )
        .is_err()
    );

    let status = MonitorStatus {
        target_id: 262,
        monitor_id: 3,
        render_luid_low: 0xABCD,
        render_luid_high: 0,
        flags: MONITOR_ARRIVED | MONITOR_SWAP_CHAIN | MONITOR_RING | MONITOR_RING_OPEN,
        surface_width: 2560,
        surface_height: 1440,
        surface_format: ring::FORMAT_RGBA16F,
        frames_acquired: 1 << 40,
        frames_pushed: 99,
        ring_generation: 4,
        width: 2560,
        height: 1440,
        refresh_mhz: 240_000,
    };
    let bytes = status.encode();
    assert_eq!(bytes[32..40], (1u64 << 40).to_le_bytes());
    assert_eq!(MonitorStatus::decode(&bytes), Ok(status));
}

#[test]
fn small_requests_round_trip_and_validate() {
    let session = SessionRequest { session_id: 9 };
    assert_eq!(SessionRequest::decode(&session.encode()), Ok(session));

    let clear = ClearFrameRingRequest {
        session_id: 9,
        generation: 4,
    };
    assert_eq!(ClearFrameRingRequest::decode(&clear.encode()), Ok(clear));
    let unnamed = ClearFrameRingRequest {
        generation: 0,
        ..clear
    };
    assert!(ClearFrameRingRequest::decode(&unnamed.encode()).is_err());

    let update = UpdateModesRequest {
        session_id: 9,
        width: 2560,
        height: 1409,
        refresh_mhz: 120_000,
    };
    assert_eq!(UpdateModesRequest::decode(&update.encode()), Ok(update));
    assert!(
        UpdateModesRequest::decode(
            &UpdateModesRequest {
                height: 0,
                ..update
            }
            .encode()
        )
        .is_err()
    );

    let pin = RenderAdapterRequest {
        luid_low: 0xD00D,
        luid_high: 1,
    };
    assert_eq!(RenderAdapterRequest::decode(&pin.encode()), Ok(pin));
    assert!(
        RenderAdapterRequest::decode(
            &RenderAdapterRequest {
                luid_low: 0,
                luid_high: 0
            }
            .encode()
        )
        .is_err()
    );
}

#[test]
fn capabilities_are_distinct_bits() {
    let caps = [CAP_HDR, CAP_UPDATE_MODES, CAP_SCOPED_CLEAR, CAP_NAMED_RING];
    for (i, a) in caps.iter().enumerate() {
        assert_eq!(a.count_ones(), 1);
        for b in &caps[i + 1..] {
            assert_eq!(a & b, 0);
        }
    }
}

fn named_ring_request() -> CreateNamedRingRequest {
    CreateNamedRingRequest {
        session_id: 0x1122_3344_5566_7788,
        generation: 3,
        slot_count: 4,
        width: 2560,
        height: 1600,
        format: ring::FORMAT_BGRA8,
        adapter_luid_low: 0x1234,
        adapter_luid_high: 0,
    }
}

#[test]
fn named_ring_request_round_trips_at_fixed_offsets() {
    let r = named_ring_request();
    let bytes = r.encode();
    assert_eq!(bytes.len(), CreateNamedRingRequest::SIZE);
    assert_eq!(bytes[0..8], 0x1122_3344_5566_7788u64.to_le_bytes());
    assert_eq!(bytes[8..12], 3u32.to_le_bytes());
    assert_eq!(bytes[16..20], 2560u32.to_le_bytes());
    assert_eq!(bytes[24..28], ring::FORMAT_BGRA8.to_le_bytes());
    assert_eq!(bytes[36..40], [0; 4]);
    assert_eq!(CreateNamedRingRequest::decode(&bytes), Ok(r));
    assert!(CreateNamedRingRequest::decode(&bytes[..39]).is_err());
}

#[test]
fn named_ring_request_refuses_bad_rings() {
    let bad = |edit: fn(&mut CreateNamedRingRequest)| {
        let mut r = named_ring_request();
        edit(&mut r);
        CreateNamedRingRequest::decode(&r.encode()).is_err()
    };
    assert!(bad(|r| r.session_id = 0));
    assert!(bad(|r| r.generation = 0));
    assert!(bad(|r| r.generation = ring::Token::GENERATION_MASK + 1));
    assert!(bad(|r| r.slot_count = 1));
    assert!(bad(|r| r.slot_count = ring::MAX_SLOTS as u32 + 1));
    assert!(bad(|r| r.width = 0));
    assert!(bad(|r| r.height = modes::MAX_DIMENSION + 1));
    assert!(bad(|r| r.format = 28));
    assert!(bad(|r| (r.adapter_luid_low, r.adapter_luid_high) = (0, 0)));
    let mut reserved = named_ring_request().encode();
    reserved[36] = 1;
    assert!(CreateNamedRingRequest::decode(&reserved).is_err());
}

#[test]
fn named_ring_reply_and_names() {
    let nonce = [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
        0xff,
    ];
    let reply = CreateNamedRingReply { nonce };
    assert_eq!(CreateNamedRingReply::decode(&reply.encode()), Ok(reply));
    assert!(CreateNamedRingReply::decode(&[0; CreateNamedRingReply::SIZE]).is_err());
    let hex = "000102030405060708090a0b0c0d0eff";
    let name = |o| ring_object_name(&nonce, o);
    assert_eq!(
        name(RingObject::Header),
        alloc::format!("Global\\BredvidDisplay-{hex}-header")
    );
    assert_eq!(
        name(RingObject::Event),
        alloc::format!("Global\\BredvidDisplay-{hex}-event")
    );
    assert_eq!(
        name(RingObject::Texture(7)),
        alloc::format!("Global\\BredvidDisplay-{hex}-slot7")
    );
    // One backslash, the namespace's: the rest of a kernel object name may not hold one.
    assert_eq!(name(RingObject::Texture(0)).matches('\\').count(), 1);
}

#[test]
fn ring_sddl_admits_system_and_the_requesting_user_only() {
    let user = "S-1-5-21-1004336348-1177238915-682003330-1001";
    assert_eq!(
        ring_object_sddl(user).as_deref(),
        Some("D:P(A;;GA;;;SY)(A;;GRGWGX;;;S-1-5-21-1004336348-1177238915-682003330-1001)")
    );
    // A Microsoft Entra ID account (authority 12) and SYSTEM itself are SIDs too.
    let entra = "S-1-12-1-2933642020-1272842449-3519746723-1386054436";
    assert_eq!(
        ring_object_sddl(entra),
        Some(alloc::format!("D:P(A;;GA;;;SY)(A;;GRGWGX;;;{entra})"))
    );
    assert!(ring_object_sddl("S-1-5-18").is_some());
    let sddl = ring_object_sddl(user).unwrap();
    // Protected, two ACEs, and neither every interactive user nor administrators.
    assert!(sddl.starts_with("D:P("));
    assert_eq!(sddl.matches("(A;;").count(), 2);
    for wide in [";;;IU)", ";;;BA)", ";;;WD)", ";;;AU)", ";;;BU)"] {
        assert!(!sddl.contains(wide), "{sddl} grants {wide}");
    }
}

#[test]
fn ring_sddl_refuses_anything_but_a_sid() {
    for bad in [
        "",
        "IU",
        "WD",
        "BA",
        "S-1-5",
        "S-1-",
        "S-1-5-",
        "S-1--5-18",
        "S-1-5--18",
        "s-1-5-18",
        "S-2-5-18",
        "S-1-5-18 ",
        " S-1-5-18",
        "S-1-0x5-18",
        "S-1-5-21-1)(A;;GA;;;WD",
        "S-1-5-21-1;WD",
        "S-1-5-12345678901",
        "S-1-5-1-2-3-4-5-6-7-8-9-10-11-12-13-14-15-16",
    ] {
        assert!(!is_sid_string(bad), "{bad:?} passed as a SID");
        assert_eq!(ring_object_sddl(bad), None, "{bad:?}");
    }
    // 15 sub-authorities is the most a SID holds; 10 digits the most a 32-bit one needs.
    assert!(is_sid_string("S-1-5-1-2-3-4-5-6-7-8-9-10-11-12-13-14-15"));
    assert!(is_sid_string("S-1-5-4294967295"));
}

#[test]
fn log_records_round_trip_one_line_each() {
    let mut buf = Vec::new();
    write_log_record(&mut buf, LOG_WARN, "ring open failed");
    write_log_record(&mut buf, LOG_INFO, "two\nlines");
    let got: Vec<_> = log_lines(&buf).collect();
    assert_eq!(
        got,
        [(LOG_WARN, "ring open failed"), (LOG_INFO, "two lines")]
    );
    assert_eq!(buf.iter().filter(|&&b| b == b'\n').count(), 2);
}
