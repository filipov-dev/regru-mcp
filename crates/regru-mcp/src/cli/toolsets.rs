use regru_mcp_core::{Toolset, available_toolsets};

use crate::clients::EXE_STEM;

pub fn run() -> anyhow::Result<()> {
    print!("{}", render(&available_toolsets()));
    Ok(())
}

fn render(toolsets: &[Toolset]) -> String {
    let width = toolsets
        .iter()
        .map(|t| t.slug.len())
        .max()
        .unwrap_or(0)
        .max("TOOLSET".len());
    let mut out = format!("{:<width$}  TOOLS  DEFAULT  DESCRIPTION\n", "TOOLSET");
    for t in toolsets {
        let default = if t.default { "yes" } else { "no" };
        out.push_str(&format!(
            "{:<width$}  {:>5}  {:<7}  {}\n",
            t.slug, t.operations, default, t.description
        ));
    }
    out.push_str(&format!(
        "\nChoose the toolsets of a profile in `{EXE_STEM} ui`; without a choice all \
         default-enabled toolsets are active. Opt-in toolsets (`DEFAULT = no`) must be selected \
         explicitly (or enabled via `*`). Tools above the allowed access level stay hidden \
         regardless of toolsets.\n"
    ));
    out
}
