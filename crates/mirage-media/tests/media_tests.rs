use mirage_media::MediaPipelineImpl;
use mirage_core::MediaPipeline;
use url::Url;

#[test]
fn test_rip_page() {
    let pipeline = MediaPipelineImpl::new();
    let page_url = Url::parse("https://example.com").unwrap();
    let html = r#"
        <html>
            <body>
                <img src="/images/test.png" alt="Test Image"/>
                <video src="/videos/test.mp4"></video>
            </body>
        </html>
    "#;

    let candidates = pipeline.rip_page(&page_url, html);
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].kind, mirage_core::MediaKind::Image);
    assert_eq!(candidates[1].kind, mirage_core::MediaKind::Video);
}
