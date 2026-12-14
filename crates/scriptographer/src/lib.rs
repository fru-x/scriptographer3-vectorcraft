//! Scriptographer in VectorCraft: Scriptographer's runtime (scriptographer-runtime) with
//! VectorCraft's documents as its projects, and the effects scripts define as VectorCraft's
//! effects. Each open document is a project, which reads the document through Paper.js's host
//! interface, loading only what scripts touch, and whose changes go back as one `document.patch`
//! of that document ([`Documents`]).

#![forbid(unsafe_code)]
#![doc(test(attr(forbid(unsafe_code))))]

mod binding;
mod documents;
mod effects;
pub mod host;
mod script_effects;
mod text;
pub mod worker;
mod writeback;

pub use binding::{DocumentFile, Documents, OpenDocument, Patch, Selected};
pub use documents::{Action, export_formats};
pub use script_effects::Effects;
pub use scriptographer_runtime::*;

/// What VectorCraft keeps in a runtime's host ([`Host::set_bridge`]).
struct State<H> {
    /// The documents the projects read from ([`Documents::bind`]).
    binding: binding::Binding<H>,
    /// The Paper.js scope ([`paper`]).
    paper: Option<H>,
    /// What the scripts asked the app to do with its documents.
    documents: documents::Queue<H>,
    /// The effects the scripts define.
    script_effects: script_effects::Defined,
}

impl<H> Default for State<H> {
    fn default() -> Self {
        Self { binding: Default::default(), paper: None, documents: Default::default(), script_effects: Default::default() }
    }
}

fn state<H: 'static>(host: &Host<H>) -> Result<&State<H>, Error> {
    host.bridge().ok_or_else(no_state)
}

fn state_mut<H: 'static>(host: &mut Host<H>) -> Result<&mut State<H>, Error> {
    host.bridge_mut().ok_or_else(no_state)
}

/// The Paper.js scope, for its `importJSON()` and `exportJSON()`.
fn paper<H: Clone + 'static>(call: &mut dyn Call<H>) -> Result<H, Error> {
    state(&call.host()?.borrow())?.paper.clone().ok_or_else(no_state)
}

/// A runtime made without [`Documents::with_documents`].
fn no_state() -> Error {
    Error::Script("the runtime reads no VectorCraft documents".into())
}
