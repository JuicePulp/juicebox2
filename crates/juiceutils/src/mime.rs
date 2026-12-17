//! MIME type guessing shared by the host and other services.

/// MIME type for an extension; text types get `charset=utf-8`.
#[must_use]
pub fn guess_mime(ext: &str) -> String {
    let mime = mime_guess::from_path(format!("file.{ext}")).first_or_octet_stream();
    if mime.type_() == mime_guess::mime::TEXT {
        format!("{mime}; charset=utf-8")
    } else {
        mime.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::guess_mime;

    #[test]
    fn text_types_carry_a_charset() {
        let mime = guess_mime("txt");
        assert!(mime.starts_with("text/plain"));
        assert!(mime.contains("charset=utf-8"));
        assert!(guess_mime("html").starts_with("text/html"));
    }

    #[test]
    fn binary_types_stay_plain() {
        assert_eq!(guess_mime("png"), "image/png");
        assert_eq!(guess_mime("bin"), "application/octet-stream");
    }
}
