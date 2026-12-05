use super::*;

#[test]
fn filter_commands_returns_all_on_empty_and_ranks_fuzzy_matches() {
    let all = filter_commands("");
    assert_eq!(all.len(), COMMANDS.len());

    let themes = filter_commands("theme");
    assert!(!themes.is_empty());
    assert_eq!(themes[0].command, PaletteCommand::SwitchTheme);

    let ide = filter_commands("ide");
    assert!(
        ide.iter()
            .any(|entry| entry.command == PaletteCommand::OpenAgentIde)
    );

    let keyword_match = filter_commands("dracula");
    assert!(!keyword_match.is_empty());
    assert_eq!(keyword_match[0].command, PaletteCommand::SwitchTheme);
}

#[test]
fn filter_themes_matches_ids_and_display_names() {
    assert_eq!(filter_themes("").len(), Theme::PRESETS.len());

    let tokyo = filter_themes("tokyo");
    assert_eq!(tokyo.len(), 1);
    assert_eq!(tokyo[0].0, "tokyo-night");

    let cat = filter_themes("mocha");
    assert_eq!(cat.len(), 1);
    assert_eq!(cat[0].0, "catppuccin-mocha");
}

#[test]
fn palette_selection_wraps_and_scrolls_cleanly() {
    let mut state = PaletteState::commands();
    assert_eq!(state.selected, 0);
    state.move_selection(-1, 5);
    assert_eq!(state.selected, COMMANDS.len() - 1);
    assert!(state.scroll + 5 >= COMMANDS.len());

    state.move_selection(1, 5);
    assert_eq!(state.selected, 0);
    assert_eq!(state.scroll, 0);
}
