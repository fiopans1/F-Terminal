use super::*;

#[test]
fn paste_keeps_commit_message_on_one_line() {
    let mut message = String::new();
    append_pasted_message(&mut message, "  feat: add\r\npaste\tsupport\n");
    assert_eq!(message, "feat: add paste support");
}

#[test]
fn paste_separates_from_an_existing_message() {
    let mut message = "fix:".to_string();
    append_pasted_message(&mut message, "clipboard");
    assert_eq!(message, "fix: clipboard");

    let mut message = "fix: ".to_string();
    append_pasted_message(&mut message, "clipboard");
    assert_eq!(message, "fix: clipboard");
}

#[test]
fn paste_ignores_empty_or_whitespace_only_text() {
    let mut message = "chore: update".to_string();
    append_pasted_message(&mut message, "");
    append_pasted_message(&mut message, " \r\n\t ");
    assert_eq!(message, "chore: update");
}
