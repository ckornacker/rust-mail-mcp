use crate::error::{Error, Result};

// Keep random-source errors recoverable for both store creation and sending.
pub fn bytes<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| Error::Random)?;
    Ok(bytes)
}

pub fn id() -> Result<uuid::Uuid> {
    Ok(uuid::Builder::from_random_bytes(bytes()?).into_uuid())
}
