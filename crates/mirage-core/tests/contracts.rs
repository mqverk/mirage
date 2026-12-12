//! Contract tests for the frozen shared types every crate depends on.

use mirage_core::*;
use std::path::PathBuf;
use std::time::Duration;

#[test]
fn ids_round_trip_through_display_and_raw() {
    let tab = TabId::new(42);
    assert_eq!(tab.raw(), 42);
    assert_eq!(tab.to_string(), "tab-42");
    assert_eq!(TabId::from(42u64), tab);

    assert_eq!(ContainerId::new(7).to_string(), "ctr-7");
    assert_eq!(WorkspaceId::new(3).to_string(), "ws-3");
    assert_eq!(DownloadId::new(9).to_string(), "dl-9");
    assert_eq!(RequestId::new(11).to_string(), "req-11");
}

#[test]
fn id_allocator_hands_out_distinct_ids() {
    let alloc = IdAllocator::new();
    let a = alloc.next();
    let b = alloc.next();
    assert_ne!(a, b);
    assert!(b > a);
}

#[test]
fn container_colours_are_distinct_and_css_valid() {
    let colours = [Rgba::DEFAULT, Rgba::WORK, Rgba::DEV, Rgba::STEALTH];
    for (i, c) in colours.iter().enumerate() {
        let css = c.to_css();
        assert_eq!(css.len(), 4);
        for ch in css {
            assert!((0.0..=1.0).contains(&ch), "{ch}");
        }
        for other in &colours[i + 1..] {
            assert_ne!(c, other);
        }
    }
    assert_eq!(Rgba::DEFAULT.to_css()[3], 1.0);
}

#[test]
fn default_container_is_default_kind_and_durable() {
    let c = Container::default_container(ContainerId::new(1));
    assert_eq!(c.kind, ContainerKind::Default);
    assert!(!c.ephemeral);
    assert!(!c.webrtc_allowed);
    assert_eq!(c.color, Rgba::DEFAULT);
    assert_eq!(c.storage_key, "containers/ctr-1");
}

#[test]
fn hibernation_defaults_match_spec() {
    let p = HibernationPolicy::default();
    assert_eq!(p.ram_budget_bytes, 1536 * 1024 * 1024);
    assert_eq!(p.idle_after, Duration::from_secs(300));
    assert!(p.keep_pinned);
    assert!(p.keep_audible);
}

#[test]
fn download_spec_carries_stream_count_and_checksum() {
    let spec = DownloadSpec {
        url: "https://a.example/f.bin".parse().unwrap(),
        dest: PathBuf::from("/tmp/f.bin"),
        streams: 16,
        headers: vec![("Referer".into(), "https://a.example/".into())],
        expected_sha256: Some("00".repeat(32)),
        speed_limit_bps: Some(1_000_000),
        container: ContainerId::new(1),
        referer: None,
    };
    assert!((8..=32).contains(&spec.streams));
    assert_eq!(spec.expected_sha256.as_ref().unwrap().len(), 64);
}

#[test]
fn download_progress_percent_is_bounded() {
    let p = DownloadProgress {
        id: DownloadId::new(1),
        url: "https://a.example/f.bin".parse().unwrap(),
        file_name: "f.bin".into(),
        status: DownloadStatus::Running,
        total_bytes: Some(200),
        downloaded_bytes: 50,
        speed_bps: 10,
        eta_secs: Some(15),
        streams: Vec::new(),
        error: None,
    };
    assert!((p.percent() - 25.0).abs() < 0.01);
}

#[test]
fn viewport_default_is_desktop() {
    let v = Viewport::default();
    assert_eq!(v.width, 1280);
    assert_eq!(v.height, 800);
    assert!((v.scale - 1.0).abs() < f32::EPSILON);
}

#[test]
fn error_types_display_honestly() {
    let e = EngineError::TabNotFound(TabId::new(5));
    assert!(e.to_string().contains("tab-5"), "{e}");

    let e = NetError::TorBootstrap("no consensus".into());
    assert!(e.to_string().contains("no consensus"), "{e}");

    let e = ProfileError::ContainerNotFound(ContainerId::new(2));
    assert!(e.to_string().contains("ctr-2"), "{e}");
}

#[test]
fn product_constants_are_set() {
    assert_eq!(PRODUCT, "Mirage");
    assert!(!VERSION.is_empty());
    assert!(DEFAULT_UA_TEMPLATE.contains("Mirage"));
}
