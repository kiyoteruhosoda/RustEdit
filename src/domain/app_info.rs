#[derive(Clone, Debug)]
pub struct AppInfo {
    pub name: String,
    pub version: String,
    pub description: String,
    pub repository: Option<String>,
    pub authors: Vec<String>,
    /// SPDX identifier from `Cargo.toml` (R-7).
    pub license: Option<String>,
}

pub trait AppInfoProvider {
    fn app_info(&self) -> AppInfo;
}
