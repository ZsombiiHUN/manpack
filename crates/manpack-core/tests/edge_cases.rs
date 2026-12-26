// SPDX-License-Identifier: MPL-2.0
//! Boundary checks that don't need audio hardware or an external server.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test may fail loudly")]

use manpack_core::dsp::{Resampler, to_f32, to_i16};
use manpack_core::jitter::{Frame, JitterBuffer, Pull};
use manpack_core::parse_address;
use manpack_core::proto::{DEFAULT_PORT, Invite, MAX_PASSWORD, SAMPLE_RATE};
use manpack_core::settings::{Profile, Settings};

#[test]
fn ports_and_ipv6() {
    for host in ["example.org", "127.0.0.1", "::1", "2001:db8::1"] {
        let address = if host.contains(':') { format!("[{host}]") } else { host.to_owned() };
        assert_eq!(parse_address(&address), Some((host.into(), DEFAULT_PORT)));
        for port in [1, DEFAULT_PORT, u16::MAX] {
            assert_eq!(parse_address(&format!("{address}:{port}")), Some((host.into(), port)));
        }
        for suffix in [":", ":-1", ":65536", ":99x"] {
            assert_eq!(parse_address(&format!("{address}{suffix}")), None);
        }
    }
}

#[test]
fn characters_after_an_ipv6_bracket_are_not_silently_discarded() {
    for address in ["[::1]24801", "[::1]junk:90", "[::1]]", "[::1] extra"] {
        assert_eq!(parse_address(address), None, "{address}");
    }
}

#[test]
fn invite_limits_count_decoded_bytes() {
    for unit in ["%", "&", "+", "\u{e9}", "\u{1f3a7}"] {
        let mut invite = Invite {
            address: "[::1]:65535".into(),
            password: unit.repeat(MAX_PASSWORD / unit.len()),
            fingerprint: "ab".repeat(32),
        };
        assert_eq!(Invite::parse(&invite.to_string()), Some(invite.clone()));
        invite.password.push('x');
        assert_eq!(Invite::parse(&invite.to_string()), None);
    }
}

fn frame(sequence: u32, last: bool) -> Frame {
    Frame { sequence, last, whisper: false, opus: vec![1], previous: None }
}

#[test]
fn the_first_two_frames_can_arrive_in_reverse_before_playout() {
    for first in [10, u32::MAX] {
        let mut buffer = JitterBuffer::default();
        let second = first.wrapping_add(1);
        buffer.push(frame(second, true), 10.0);
        buffer.push(frame(first, false), 11.0);
        let played: Vec<_> = (0..50)
            .filter_map(|tick| match buffer.pull(20.0 + f64::from(tick) * 10.0) {
                Pull::Frame { packet, .. } => Some(packet.sequence),
                _ => None,
            })
            .collect();
        assert_eq!(played, [first, second], "{:?}", buffer.stats);
        assert!(!buffer.is_playing());
    }
}

#[test]
fn reordered_and_repeated_frames_play_once_across_wraparound() {
    let mut buffer = JitterBuffer::default();
    let first = u32::MAX - 2;
    for n in [0, 0, 2, 1, 2, 4, 3, 4] {
        buffer.push(frame(first.wrapping_add(n), n == 4), 50.0);
    }
    for n in 0..5 {
        let packet = frame(first.wrapping_add(n), n == 4);
        assert_eq!(buffer.pull(100.0 + f64::from(n) * 10.0), Pull::Frame { packet, squeeze: None });
    }
    buffer.push(frame(first, false), 151.0);
    assert_eq!(buffer.pull(200.0), Pull::Idle);
    assert_eq!((buffer.stats.played, buffer.stats.lost), (5, 0));
}

#[test]
fn a_repair_across_wraparound_preserves_the_whisper() {
    let mut buffer = JitterBuffer::default();
    buffer.push(Frame { whisper: true, ..frame(u32::MAX - 1, false) }, 0.0);
    buffer.push(Frame { whisper: true, previous: Some(vec![2]), ..frame(0, true) }, 20.0);
    let repaired = Frame { whisper: true, opus: vec![2], ..frame(u32::MAX, false) };
    assert!(matches!(buffer.pull(30.0), Pull::Frame { .. }));
    assert_eq!(buffer.pull(40.0), Pull::Frame { packet: repaired, squeeze: None });
    assert!(matches!(buffer.pull(50.0), Pull::Frame { packet: Frame { last: true, .. }, .. }));
    assert_eq!(buffer.pull(60.0), Pull::Idle);
    assert_eq!(buffer.stats.lost, 0);
}

#[test]
fn every_pcm_sample_round_trips() {
    for sample in i16::MIN..=i16::MAX {
        assert_eq!(to_i16(to_f32(sample)), sample);
    }
    assert_eq!((to_i16(-1.5), to_i16(1.5)), (i16::MIN, i16::MAX));
}

#[test]
fn stereo_resampling_is_independent_of_callback_size() {
    for rate in [8_000, 22_050, 44_100, SAMPLE_RATE, 96_000, 192_000] {
        let mut input = vec![0.0; 2 * (rate as usize / 10)];
        input[200] = 0.75;
        let mut whole = Vec::new();
        Resampler::new(rate, SAMPLE_RATE, 2).unwrap().push(&input, &mut whole);
        assert_eq!(whole.len() % 2, 0);
        assert!(whole.as_chunks::<2>().0.iter().all(|p| p[0].is_finite() && p[1] == 0.0), "{rate}");
        assert!(whole.iter().any(|s| s.abs() > 0.01), "{rate}");
        let mut stream = Resampler::new(rate, SAMPLE_RATE, 2).unwrap();
        let mut parts = Vec::new();
        for part in input.chunks(127) {
            stream.push(&[], &mut parts);
            stream.push(part, &mut parts);
        }
        assert_eq!(whole.len(), parts.len(), "{rate}");
        assert!(whole == parts, "{rate}");
    }
}

#[test]
fn resampler_rejects_zero_channels() {
    assert!(Resampler::new(44_100, SAMPLE_RATE, 0).is_err());
}

#[test]
fn microphone_recovers_after_one_bad_sample() {
    use manpack_core::dsp::{MicChain, MicOptions};
    use manpack_core::proto::FRAME;
    let options = MicOptions { noise_suppression: false, auto_gain: false, gain_db: 0.0 };
    for senseless in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, f32::MIN] {
        let mut chain = MicChain::default();
        let mut bad = [0.0; FRAME];
        bad[FRAME - 1] = senseless;
        chain.process(&mut bad, options);
        assert!(bad.iter().all(|s| s.is_finite()), "{senseless}");
        let mut clean = [0.0; FRAME];
        clean[0] = 0.5;
        let level = chain.process(&mut clean, options);
        assert!(clean.iter().all(|s| s.is_finite()) && clean[0].abs() > 0.1, "{senseless}");
        assert!(level.speech.is_finite() && level.db.is_finite(), "{senseless}");
    }
}

#[test]
fn echo_cancellation_recovers_after_one_bad_sample() {
    use manpack_core::echo::EchoCancel;
    use manpack_core::proto::FRAME;
    let tone = |n: usize| (n as f32 * 0.05).sin() * 0.3;
    for senseless in [f32::NAN, f32::INFINITY, f32::MAX] {
        let mut echo = EchoCancel::default();
        let mut loudest = 0f32;
        for block in 0..100 {
            let mut mic: [f32; FRAME] = std::array::from_fn(|i| tone(block * FRAME + i));
            if block == 10 {
                mic[7] = senseless;
            }
            echo.played(&[0.0; FRAME], 1);
            echo.clean(&mut mic);
            assert!(mic.iter().all(|s| s.is_finite()), "{senseless} in block {block}");
            if block > 50 {
                loudest = mic.iter().fold(loudest, |l, s| l.max(s.abs()));
            }
        }
        assert!(loudest > 0.1, "{senseless}: {loudest}");
    }
}

#[test]
fn interrupted_writes_and_corrupt_settings_are_recoverable() {
    let dir = std::env::temp_dir().join(format!("manpack-edge-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let profile = Profile::open(&dir).unwrap();
    let path = dir.join("settings.toml");
    let tmp = dir.join("settings.tmp");
    let mut settings = Settings { name: "First".into(), ..Settings::default() };
    profile.save_settings(&settings).unwrap();
    std::fs::create_dir(&tmp).unwrap();
    "Second".clone_into(&mut settings.name);
    assert!(profile.save_settings(&settings).is_err());
    assert_eq!(profile.load_settings().unwrap().name, "First");
    std::fs::remove_dir(&tmp).unwrap();
    std::fs::write(&tmp, "partial").unwrap();
    profile.save_settings(&settings).unwrap();
    assert_eq!(profile.load_settings().unwrap(), settings);
    for bytes in [&b"name = '"[..], &[0xff, 0xfe], b"release_delay = -1"] {
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(profile.load_settings().unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(profile.plugins()).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
