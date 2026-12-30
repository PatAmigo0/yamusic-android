//! Чистый звуковой тракт: декодирование, поток, ресемплинг, эквалайзер, кроссфейд, аудиовыход.

pub mod ahead;
pub mod deck;
pub mod decode;
pub mod eq;
pub mod fade;
pub mod flac;
pub mod output;
mod limit;
mod resample;
mod ring;
#[cfg(test)]
mod speed;
pub mod stream;
pub mod tap;
pub mod track;
