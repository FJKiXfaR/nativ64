//! SPIR-V emission (not translated yet: every program is refused).

use super::container::Container;
use super::decode::Program;

#[derive(Debug)]
pub struct Unsupported(pub String);

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub fn translate(_c: &Container, _p: &Program) -> Result<Vec<u32>, Unsupported> {
    Err(Unsupported("not implemented".into()))
}
