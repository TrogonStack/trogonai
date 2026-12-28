use super::*;

#[test]
fn channel_post_text_bounds_and_redacts_debug() -> Result<(), ChannelTextError> {
    assert!(ChannelPostText::new("é\n".into()).is_ok());
    assert_eq!(ChannelPostText::new("é".repeat(1024))?.into_string().len(), 2048);
    for text in [" \n".into(), String::new(), "x".repeat(2049)] {
        assert!(ChannelPostText::new(text).is_err());
    }
    let text = ChannelPostText::new("secret-body".into())?;
    let debug = format!("{text:?}");
    assert!(!debug.contains("secret-body"));
    assert!(debug.contains("utf8_bytes"));
    Ok(())
}
