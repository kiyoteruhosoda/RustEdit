//! Turns the flat list of plugin commands into a menu tree.

use crate::plugin::CommandSpec;

/// One level of the menu bar.
#[derive(Debug, Default, PartialEq)]
pub struct MenuNode {
    pub name: String,
    pub children: Vec<MenuNode>,
    /// Indices into the command list.
    pub commands: Vec<usize>,
}

impl MenuNode {
    fn child(&mut self, name: &str) -> &mut MenuNode {
        let at = match self.children.iter().position(|c| c.name == name) {
            Some(at) => at,
            None => {
                self.children.push(MenuNode {
                    name: name.to_string(),
                    ..MenuNode::default()
                });
                self.children.len() - 1
            }
        };
        &mut self.children[at]
    }
}

/// Group commands by their menu path, keeping first-seen order. `first` lists
/// top-level menus that keep their place even if a plugin registers late; one
/// that ends up with nothing in it is dropped.
pub fn build_tree(commands: &[CommandSpec], first: &[&str]) -> MenuNode {
    let mut root = MenuNode::default();
    for name in first {
        root.child(name);
    }
    for (index, command) in commands.iter().enumerate() {
        let Some(path) = command.menu else { continue };
        if path.starts_with('@') {
            continue;
        }
        let mut node = &mut root;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            node = node.child(part);
        }
        node.commands.push(index);
    }
    root.children
        .retain(|c| !c.commands.is_empty() || !c.children.is_empty());
    root
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::{CONTEXT_MENU, CommandSpec};

    fn cmd(menu: Option<&'static str>) -> CommandSpec {
        let mut c = CommandSpec::new("x", "x");
        c.menu = menu;
        c
    }

    #[test]
    fn a_fixed_menu_with_nothing_in_it_is_dropped() {
        let root = build_tree(&[cmd(Some("View"))], &["Edit", "View"]);
        let names: Vec<&str> = root.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["View"]);
    }

    #[test]
    fn plugins_can_add_menus_and_submenus() {
        let cmds = [
            cmd(Some("File")),
            cmd(Some("Edit")),
            cmd(Some("Tools/Format")),
            cmd(Some("Tools/Format")),
            cmd(Some("Tools")),
            cmd(None),
            cmd(Some(CONTEXT_MENU)),
        ];
        let root = build_tree(&cmds, &["File", "Edit"]);
        let names: Vec<&str> = root.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["File", "Edit", "Tools"]);
        assert_eq!(root.children[1].commands, [1]);
        let tools = &root.children[2];
        assert_eq!(tools.commands, [4]);
        assert_eq!(tools.children[0].name, "Format");
        assert_eq!(tools.children[0].commands, [2, 3]);
    }
}
