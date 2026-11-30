use crate::types::FileEncoding;

#[derive(Clone, Copy, Debug)]
pub struct ReopenWithEncodingCommand {
    pub selected_encoding: FileEncoding,
}
