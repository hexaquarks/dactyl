use std::io;

use crate::paper::PaperId;

pub(crate) fn file_stem(id: &PaperId) -> io::Result<String> {
    if let PaperId::OpenAlex {
        openalex_id,
        pdf_digest,
    } = id
    {
        PaperId::openalex(openalex_id, pdf_digest).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "Invalid OpenAlex edition")
        })?;

        return Ok(format!("openalex-{openalex_id}-{pdf_digest}"));
    }

    let valid = id.work_id().split('/').all(|part| {
        part.starts_with(|character: char| character.is_ascii_alphanumeric())
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    });

    if !valid {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Invalid arXiv identifier: {}", id.work_id()),
        ));
    }

    // Legacy IDs contain an archive separator. An underscore can't occur in the input.
    Ok(id.to_string().replace('/', "_"))
}
