use std::io;

use crate::paper::PaperId;

pub(crate) fn file_stem(id: &PaperId) -> io::Result<String> {
    let valid = id.arxiv_id().split('/').all(|part| {
        part.starts_with(|character: char| character.is_ascii_alphanumeric())
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    });

    if !valid {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Invalid arXiv identifier: {}", id.arxiv_id()),
        ));
    }

    // Legacy IDs contain an archive separator. An underscore can't occur in the input.
    Ok(id.to_string().replace('/', "_"))
}
