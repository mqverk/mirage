use mirage_core::DownloadId;

#[test]
fn test_download_id() {
    let id = DownloadId::new(123);
    assert_eq!(id.raw(), 123);
    assert_eq!(format!("{}", id), "dl-123");
}
