//! rex-anix-blocks: one Rex block plugin process providing the anix tree,
//! text viewer, and ttt opener proxy blocks.

mod git;
mod jobs;
mod layout;
mod log;
mod opener;
mod paths;
mod proc;
mod tree;
mod viewer;

fn main() -> std::io::Result<()> {
    rex_block::Plugin::new()
        .block::<tree::Tree>()
        .block::<viewer::Viewer>()
        .block::<opener::Opener>()
        .serve()
}
