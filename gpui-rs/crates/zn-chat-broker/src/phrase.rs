//! What Zinc's questions to the user say. The broker says what is meant and the app puts it in
//! the user's language. None of it is sent to the assistant.

use crate::host::SpeechFrom;

/// A title, label or value of a question.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Phrase {
    /// A name or a value, as it is.
    As(String),
    Yes,
    No,
    /// What a call of a tool does: the tool's name, the action of a tool with several, and the
    /// English words for a tool the app does not know, such as a plugin's.
    Tool {
        name: String,
        action: Option<String>,
        english: String,
    },
    /// The label of a tool's argument.
    Argument { name: String, english: String },
    /// The label of a field of a paper.
    Field { name: String, english: String },
    More,
    MoreDetails(usize),
    /// Whether to show this many pages, or this many more.
    LookAtPages { pages: u32, more: bool },
    ReadAloudOnline,
    Paper,
    Pages,
    LookedAtSoFar,
    LookedAtBy,
    Cost,
    TooMuch,
    Later,
    From,
    Voice,
    /// `total` is 0 when not known.
    PageRange { first: u32, last: u32, total: u32 },
    PageCount(u32),
    /// What pictures cost, of the assistant's own allowance or of the one that looks for it.
    PictureCost { tokens: u64, own: bool },
    /// The tokens the assistant still has room for.
    Room(u64),
    AsksAgain(u32),
    Place(SpeechFrom),
    ProviderCharges,
    Group,
    /// Everyone in the group gets the file that the assistant makes.
    EveryoneInGroup,
    /// Whether a plugin's tool may run once.
    RunPluginTool,
    Plugin,
    PluginTool,
    /// What is sent to a plugin: one argument under its own name, or all of it.
    SentArgument(String),
    Sent,
    SentNothing,
}
