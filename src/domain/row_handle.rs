#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct RowHandle {
    pub file_id: u32,
    pub line_no: u64,
    pub offset: u64,
    pub version: u32,
}

impl RowHandle {
    pub const fn new(file_id: u32, line_no: u64, offset: u64, version: u32) -> Self {
        Self {
            file_id,
            line_no,
            offset,
            version,
        }
    }
}
