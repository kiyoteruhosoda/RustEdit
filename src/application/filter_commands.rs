#[derive(Clone, Debug, Default)]
pub struct ApplyFilterCommand {
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct UndoFilterCommand;

#[derive(Clone, Debug, Default)]
pub struct ClearFilterCommand;
