use std::process::Command;

fn stdout_of(command: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(command)
        .args(args)
        .output()
        .map_err(|e| format!("Failed to execute {command}: {e}"))?;

    if !output.status.success() {
        return Err(format!(
            "{command} command failed with status: {}",
            output.status
        ));
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn is_clamshell() -> Result<bool, String> {
    let stdout = stdout_of("ioreg", &["-r", "-k", "AppleClamshellState", "-d", "4"])?;
    Ok(stdout.contains("\"AppleClamshellState\" = Yes"))
}

pub fn is_laptop() -> Result<bool, String> {
    Ok(stdout_of("pmset", &["-g", "batt"])?.contains("InternalBattery"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioreg_runs_with_our_arguments() {
        assert!(is_clamshell().is_ok());
    }

    #[test]
    fn pmset_runs_with_our_arguments() {
        assert!(is_laptop().is_ok());
    }
}
