#[derive(Clone, Debug)]
pub struct JumpCommand {
    pub raw_input: String,
    pub max_line: u64,
}

#[derive(Clone, Debug)]
pub struct JumpTarget {
    pub line_no: u64,
}

#[derive(Clone, Debug)]
pub enum JumpValidationError {
    Empty,
    InvalidNumber,
    OutOfRange { max_line: u64 },
}

impl JumpValidationError {
    pub fn message(&self) -> String {
        match self {
            Self::Empty => "Please enter a line number.".to_string(),
            Self::InvalidNumber => {
                "Line number must be a positive integer (digits only).".to_string()
            }
            Self::OutOfRange { max_line } => {
                format!("Line number must be in range 1..={max_line}.")
            }
        }
    }
}

pub fn validate_jump_command(command: &JumpCommand) -> Result<JumpTarget, JumpValidationError> {
    let normalized = command.raw_input.replace([',', '_'], "");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return Err(JumpValidationError::Empty);
    }
    let line_no = trimmed
        .parse::<u64>()
        .map_err(|_| JumpValidationError::InvalidNumber)?;
    if !(1..=command.max_line).contains(&line_no) {
        return Err(JumpValidationError::OutOfRange {
            max_line: command.max_line,
        });
    }
    Ok(JumpTarget { line_no })
}
