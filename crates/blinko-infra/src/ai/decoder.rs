use blinko_core::domain::ai::{AiError, AiResult};

/// Bound incomplete frames; line boundaries work across arbitrary bytes/UTF-8 chunks.
const MAX_FRAME_BYTES: usize = 1024 * 1024;

#[derive(Default)]
pub(super) struct SseDecoder {
    line: Vec<u8>,
    data: Vec<u8>,
    frame_bytes: usize,
    skip_lf: bool,
    has_data: bool,
}

impl SseDecoder {
    pub(super) fn feed(&mut self, bytes: &[u8]) -> Vec<AiResult<String>> {
        let mut frames = Vec::new();
        for &byte in bytes {
            if self.skip_lf {
                self.skip_lf = false;
                if byte == b'\n' {
                    continue;
                }
            }
            self.frame_bytes += 1;
            if self.frame_bytes > MAX_FRAME_BYTES {
                frames.push(Err(AiError::MalformedStream));
                return frames;
            }
            if byte == b'\r' || byte == b'\n' {
                self.skip_lf = byte == b'\r';
                if self.line.is_empty() {
                    if self.has_data {
                        self.data.pop(); // final data-line newline
                        let frame = String::from_utf8(std::mem::take(&mut self.data))
                            .map_err(|_| AiError::MalformedStream);
                        let failed = frame.is_err();
                        frames.push(frame);
                        if failed {
                            return frames;
                        }
                        self.has_data = false;
                    }
                    self.frame_bytes = 0;
                } else {
                    let line = std::mem::take(&mut self.line);
                    if line == b"data" || line.starts_with(b"data:") {
                        let mut value = line.get(5..).unwrap_or_default();
                        if value.starts_with(b" ") {
                            value = &value[1..];
                        }
                        self.data.extend_from_slice(value);
                        self.data.push(b'\n');
                        self.has_data = true;
                    }
                }
            } else {
                self.line.push(byte);
            }
        }
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arbitrary_byte_splits_preserve_unicode_multiline_and_all_newlines() {
        let bytes = ": heartbeat\r\nid: ignored\r\ndata: {\r\ndata: \"text\":\"你好\"}\r\n\r\ndata: [DONE]\r\r".as_bytes();
        let expected = vec!["{\n\"text\":\"你好\"}", "[DONE]"];
        for split in 0..=bytes.len() {
            let mut decoder = SseDecoder::default();
            let mut actual = decoder.feed(&bytes[..split]);
            actual.extend(decoder.feed(&bytes[split..]));
            assert_eq!(
                actual.into_iter().collect::<AiResult<Vec<_>>>().unwrap(),
                expected
            );
        }
    }

    #[test]
    fn oversized_incomplete_frames_and_invalid_utf8_are_rejected() {
        assert!(matches!(
            SseDecoder::default()
                .feed(&vec![b'x'; MAX_FRAME_BYTES + 1])
                .last(),
            Some(Err(AiError::MalformedStream))
        ));
        assert!(matches!(
            SseDecoder::default().feed(b"data: \xff\n\n").last(),
            Some(Err(AiError::MalformedStream))
        ));
    }
}
