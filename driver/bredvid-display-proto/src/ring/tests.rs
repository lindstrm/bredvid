use super::*;
use std::vec::Vec;

fn words() -> Vec<AtomicU64> {
    (0..SECTION_BYTES / 8).map(|_| AtomicU64::new(0)).collect()
}

#[test]
fn formats_round_trip_through_the_wire() {
    for format in [Format::Bgra8, Format::Rgba16F] {
        assert_eq!(Format::from_wire(format.wire()), Some(format));
        assert!(supported_format(format.wire()));
    }
    assert_eq!(Format::from_wire(24), None, "R10G10B10A2 is never pushed");
    assert_eq!(Format::Rgba16F.bytes(), 8);
}

#[test]
fn tokens_pack_into_their_fields() {
    let t = Token {
        generation: 0x00AB_CDEF,
        seq: 0xDEAD_BEEF,
        slot: 3,
    };
    assert_eq!(t.pack(), 0xABCD_EFDE_ADBE_EF03);
    assert_eq!(Token::unpack(t.pack()), t);
    // Generation keeps 24 bits; a wider one cannot leak into the sequence.
    let wide = Token {
        generation: 0x0100_0001,
        ..t
    };
    assert_eq!(Token::unpack(wide.pack()).generation, 1);
    assert_eq!(Token::unpack(wide.pack()).seq, 0xDEAD_BEEF);
}

#[test]
fn the_header_fits_its_page_and_initialises() {
    assert_eq!(HEADER_BYTES, 640);
    let w = words();
    assert!(Header::new(&w[..HEADER_WORDS - 1]).is_none());
    let h = Header::new(&w).unwrap();
    assert_eq!(h.layout(), None, "uninitialised");
    let layout = Layout {
        slot_count: 4,
        width: 3840,
        height: 2160,
        format: FORMAT_RGBA16F,
        generation: 7,
    };
    w[W_LATEST].store(123, Ordering::Relaxed);
    h.init(layout);
    assert_eq!(h.layout(), Some(layout));
    assert_eq!(h.latest(), None, "init clears a stale publish");
    assert_eq!(
        w[W_MAGIC].load(Ordering::Relaxed).to_le_bytes(),
        *b"BVDDRING"
    );
    assert_eq!(w[W_LAYOUT].load(Ordering::Relaxed), pair(RING_VERSION, 4));
    w[W_LAYOUT].store(pair(2, 4), Ordering::Relaxed);
    assert_eq!(h.layout(), None, "Rubylight's fence ring");
    w[W_LAYOUT].store(pair(3, 4), Ordering::Relaxed);
    assert_eq!(h.layout(), None, "another ring version");
}

#[test]
fn driver_writes_reach_the_host_view() {
    let w = words();
    let driver = Header::new(&w).unwrap();
    let host = Header::new(&w).unwrap();
    host.init(Layout {
        slot_count: 3,
        width: 1920,
        height: 1080,
        format: FORMAT_BGRA8,
        generation: 1,
    });
    let meta = SlotMeta {
        seq: 5,
        present_qpc: 1_000_000,
        acquire_qpc: 1_000_100,
        publish_qpc: 1_000_200,
        frame_number: 77,
    };
    driver.write_slot(2, meta);
    driver.publish(Token {
        generation: 1,
        seq: 5,
        slot: 2,
    });
    driver.set_status(STATUS_STREAMING, 0);
    driver.set_surface(1920, 1080, FORMAT_BGRA8);
    driver.count_acquired();
    driver.count_dropped();
    driver.beat(42);
    assert_eq!(host.slot(2), meta);
    assert_eq!(host.slot(1), SlotMeta::default());
    assert_eq!(
        host.latest(),
        Some(Token {
            generation: 1,
            seq: 5,
            slot: 2
        })
    );
    assert_eq!(host.status(), (STATUS_STREAMING, 0));
    assert_eq!(host.surface(), (1920, 1080, FORMAT_BGRA8));
    assert_eq!(host.heartbeat(), 42);
    assert_eq!(
        host.counters(),
        Counters {
            acquired: 1,
            pushed: 1,
            dropped: 1,
            overwritten: 0
        }
    );
    // An out-of-range slot index is clamped, never an out-of-bounds read.
    let _ = host.slot(usize::MAX);
}

#[test]
fn host_rate_hint_and_consumed_use_reserved_header_words_without_growing_header() {
    assert_eq!(W_HOST_CONSUMED, 14);
    assert_eq!(W_STREAM_RATE_MHZ, 15);
    assert_eq!(W_SLOTS, 16);
    assert_eq!(HEADER_WORDS, 80);
    assert_eq!(HEADER_BYTES, 640);

    let w = words();
    let host = Header::new(&w).unwrap();
    let driver = Header::new(&w).unwrap();
    host.init(Layout {
        slot_count: 6,
        width: 3840,
        height: 2160,
        format: FORMAT_RGBA16F,
        generation: 2,
    });
    assert_eq!(driver.stream_rate_mhz(), 0);
    assert_eq!(driver.host_consumed(), 0);

    for rate in [59_940, 60_000, 144_000, 1_000_000, 0] {
        host.set_stream_rate_mhz(rate);
        assert_eq!(driver.stream_rate_mhz(), rate);
    }
    host.set_stream_rate_mhz(120_000);
    host.set_consumed(42);
    assert_eq!(driver.host_consumed(), 42);
    assert_eq!(driver.stream_rate_mhz(), 120_000);
    assert_eq!(driver.slot(0), SlotMeta::default());
}

/// A model of the textures' keyed mutexes: `None` = held, `Some(key)` = released with key.
struct Mutexes(Vec<Option<u64>>);

impl Mutexes {
    fn new(n: usize) -> Self {
        Self(std::vec![Some(KEY_DRIVER); n])
    }
    fn take(&mut self, slot: usize, key: u64) -> bool {
        if self.0[slot] == Some(key) {
            self.0[slot] = None;
            true
        } else {
            false
        }
    }
    fn release(&mut self, slot: usize, key: u64) {
        assert_eq!(self.0[slot], None, "release of a free mutex");
        self.0[slot] = Some(key);
    }
}

/// The driver's whole publish step against the model.
fn push(picker: &mut Picker, m: &mut Mutexes) -> Option<Claim> {
    let claim = picker.claim(|s, key| m.take(s, key))?;
    let seq = picker.next_seq();
    m.release(claim.slot(), KEY_HOST);
    picker.published(claim.slot(), seq);
    Some(claim)
}

#[test]
fn the_driver_fills_free_slots_before_reclaiming() {
    let mut m = Mutexes::new(3);
    let mut p = Picker::new(3);
    assert_eq!(push(&mut p, &mut m), Some(Claim::Free(0)));
    assert_eq!(push(&mut p, &mut m), Some(Claim::Free(1)));
    assert_eq!(push(&mut p, &mut m), Some(Claim::Free(2)));
    // The host took none: the oldest unconsumed frame (slot 0) goes first.
    assert_eq!(push(&mut p, &mut m), Some(Claim::Reclaimed(0)));
    assert_eq!(push(&mut p, &mut m), Some(Claim::Reclaimed(1)));
    assert_eq!(p.next_seq(), 6);
}

#[test]
fn the_newest_publish_is_the_seed_for_a_replacement_ring() {
    let mut m = Mutexes::new(3);
    let mut p = Picker::new(3);
    assert_eq!(p.newest(), None, "nothing published yet");
    for _ in 0..4 {
        push(&mut p, &mut m);
    }
    // Slots 0..2 carried 1..3, then slot 0 was reclaimed for 4.
    assert_eq!(p.newest(), Some(0));
    push(&mut p, &mut m);
    assert_eq!(p.newest(), Some(1));
}

#[test]
fn a_slot_the_host_returned_is_free_again() {
    let mut m = Mutexes::new(2);
    let mut p = Picker::new(2);
    push(&mut p, &mut m);
    push(&mut p, &mut m);
    // The host consumes slot 1 (newest) and hands it back.
    assert!(m.take(1, KEY_HOST));
    m.release(1, KEY_DRIVER);
    // Slot 1 is free; slot 0 is published but older. Free wins even though slot 0 is
    // older, because a reclaim loses a frame the host could still take.
    assert_eq!(push(&mut p, &mut m), Some(Claim::Free(1)));
}

#[test]
fn the_driver_drops_rather_than_waits_when_the_host_holds_everything() {
    let mut m = Mutexes::new(2);
    let mut p = Picker::new(2);
    push(&mut p, &mut m);
    push(&mut p, &mut m);
    // The host is reading both.
    assert!(m.take(0, KEY_HOST));
    assert!(m.take(1, KEY_HOST));
    assert_eq!(push(&mut p, &mut m), None);
    assert_eq!(p.next_seq(), 3, "a drop consumes no sequence number");
    // One comes back: the driver resumes on it.
    m.release(0, KEY_DRIVER);
    assert_eq!(push(&mut p, &mut m), Some(Claim::Free(0)));
}

#[test]
fn a_never_written_slot_is_not_reclaimed_with_the_host_key() {
    // A texture nobody wrote is released under KEY_DRIVER; trying KEY_HOST on it would
    // fail anyway, but the picker must not even rely on that.
    let p = Picker::new(3);
    let mut tried = Vec::new();
    let claim = p.claim(|s, key| {
        tried.push((s, key));
        false
    });
    assert_eq!(claim, None);
    assert!(tried.iter().all(|&(_, key)| key == KEY_DRIVER));
}

#[test]
fn the_host_takes_only_new_frames_of_its_own_ring() {
    let mut c = Consumer::new(4, 3);
    let token = |generation, seq, slot| {
        Some(Token {
            generation,
            seq,
            slot,
        })
    };
    assert_eq!(c.wanted(None), None);
    assert_eq!(c.wanted(token(4, 1, 2)), Some(2));
    assert_eq!(c.wanted(token(3, 9, 0)), None, "an old ring's publish");
    assert_eq!(c.wanted(token(4, 9, 3)), None, "a slot outside the ring");
    c.consumed(5);
    assert_eq!(c.last(), 5);
    assert_eq!(c.wanted(token(4, 5, 1)), None, "already consumed");
    assert_eq!(c.wanted(token(4, 6, 1)), Some(1));
    // Meta read under the mutex: a reclaim may have made it newer, never older.
    let meta = |seq| SlotMeta {
        seq,
        ..Default::default()
    };
    assert!(c.fresh(&meta(6)));
    assert!(c.fresh(&meta(9)));
    assert!(!c.fresh(&meta(5)));
    assert!(!c.fresh(&meta(0)));
}

#[test]
fn a_reassigned_swap_chain_continues_the_rings_sequence() {
    // The picker belongs to the ring, so a worker started for a replacement swap chain on
    // the same ring publishes after what the host already consumed.
    let mut m = Mutexes::new(4);
    let mut picker = Picker::new(4);
    let mut consumer = Consumer::new(3, 4);
    let host_takes = |m: &mut Mutexes, consumer: &mut Consumer, token: Token| {
        let slot = consumer.wanted(Some(token))?;
        assert!(m.take(slot, KEY_HOST));
        consumer.consumed(u64::from(token.seq));
        m.release(slot, KEY_DRIVER);
        Some(slot)
    };
    let publish = |picker: &mut Picker, m: &mut Mutexes| {
        let claim = push(picker, m).expect("a slot");
        Token {
            generation: 3,
            seq: picker.next_seq() - 1,
            slot: claim.slot() as u8,
        }
    };
    for _ in 0..1000 {
        let token = publish(&mut picker, &mut m);
        assert!(host_takes(&mut m, &mut consumer, token).is_some());
    }
    // The swap chain is reassigned: the new worker reuses the ring's picker.
    let token = publish(&mut picker, &mut m);
    assert_eq!(token.seq, 1001);
    assert!(host_takes(&mut m, &mut consumer, token).is_some());
    // A picker restarted at 1 would publish frames the host rejects as consumed until
    // the sequence caught up: the freeze this ownership prevents.
    let mut restarted = Picker::new(4);
    let token = publish(&mut restarted, &mut m);
    assert_eq!(token.seq, 1);
    assert_eq!(consumer.wanted(Some(token)), None);
}

#[test]
fn end_to_end_the_host_always_sees_the_newest_frame() {
    let w = words();
    let header = Header::new(&w).unwrap();
    let layout = Layout {
        slot_count: 3,
        width: 640,
        height: 480,
        format: FORMAT_BGRA8,
        generation: 9,
    };
    header.init(layout);
    let mut m = Mutexes::new(3);
    let mut picker = Picker::new(3);
    let mut consumer = Consumer::new(layout.generation, layout.slot_count);
    let mut seen = Vec::new();
    for frame in 1..=20u64 {
        // Driver: three frames per host poll, so the host must skip.
        let claim = picker.claim(|s, key| m.take(s, key)).expect("a slot");
        let seq = picker.next_seq();
        header.write_slot(
            claim.slot(),
            SlotMeta {
                seq: u64::from(seq),
                present_qpc: frame * 100,
                ..Default::default()
            },
        );
        m.release(claim.slot(), KEY_HOST);
        picker.published(claim.slot(), seq);
        header.publish(Token {
            generation: layout.generation,
            seq,
            slot: claim.slot() as u8,
        });
        if frame % 3 != 0 {
            continue;
        }
        // Host.
        let slot = consumer.wanted(header.latest()).expect("a new frame");
        assert!(m.take(slot, KEY_HOST));
        let meta = header.slot(slot);
        assert!(consumer.fresh(&meta));
        consumer.consumed(meta.seq);
        m.release(slot, KEY_DRIVER);
        seen.push(meta.present_qpc);
    }
    assert_eq!(seen, [300, 600, 900, 1200, 1500, 1800]);
}
