//! The words of a question Zinc asks before the assistant does something: a change of the
//! library, many pages as pictures, an online voice, a plugin's tool. In the user's language; names and values
//! stay as they are.

use zn_chat_broker::{Phrase, SpeechFrom};
use zn_i18n::{Arg, MsgId, format_int, t, tf, tp};

/// What a call of one of Zinc's tools does.
fn tool_message(name: &str, action: Option<&str>) -> Option<MsgId> {
    Some(match (name, action) {
        ("manage_notes", Some("create")) => MsgId::AskCreateNote,
        ("manage_notes", Some("append")) => MsgId::AskAppendNote,
        ("manage_notes", Some("update")) => MsgId::AskUpdateNote,
        ("manage_agent_file", Some("append")) => MsgId::AskAppendAiNotes,
        ("manage_agent_file", Some("replace" | "update")) => MsgId::AskUpdateAiNotes,
        ("manage_collections", Some("update")) => MsgId::AskUpdateCollection,
        ("manage_collections", Some("delete")) => MsgId::AskDeleteCollection,
        ("manage_tags", Some("rename")) => MsgId::AskRenameTag,
        ("manage_tags", Some("delete")) => MsgId::AskDeleteTags,
        ("create_collection", None) => MsgId::AskCreateCollection,
        ("add_items", None) => MsgId::AskAddItems,
        ("add_to_collection", None) => MsgId::AskAddToCollection,
        ("remove_from_collection", None) => MsgId::AskRemoveFromCollection,
        ("add_tags", None) => MsgId::AskAddTags,
        ("remove_tags", None) => MsgId::AskRemoveTags,
        ("update_item", None) => MsgId::AskUpdateItem,
        ("apply_reference_updates", None) => MsgId::AskApplyReferenceUpdates,
        ("trash_item", None) => MsgId::AskTrashItem,
        ("restore_item", None) => MsgId::AskRestoreItem,
        ("scan_document_citations", None) => MsgId::AskScanCitations,
        ("pdf_annotate", None) => MsgId::AskAnnotatePdf,
        ("pdf_edit", None) => MsgId::AskEditPdf,
        ("create_agent_file", None) => MsgId::AskCreateAiNotes,
        ("manage_agent_file", None) => MsgId::AskManageAiNotes,
        ("manage_notes", None) => MsgId::AskManageNotes,
        ("manage_collections", None) => MsgId::AskManageCollections,
        ("manage_tags", None) => MsgId::AskManageTags,
        ("export_items", None) => MsgId::AskExportItems,
        ("import_items", None) => MsgId::AskImportItems,
        ("backup_library", None) => MsgId::AskBackupLibrary,
        ("join_backup_files", None) => MsgId::AskJoinBackupFiles,
        _ => return None,
    })
}

/// The label of an argument of one of Zinc's tools.
fn argument_message(name: &str) -> Option<MsgId> {
    Some(match name {
        "key" | "keys" | "itemKey" | "itemKeys" => MsgId::AskArgFor,
        "parentKey" => MsgId::AskArgUnder,
        "op" => MsgId::AskArgAction,
        "markdown" | "html" => MsgId::AskArgText,
        "library" => MsgId::AskArgLibrary,
        "name" => MsgId::AskArgName,
        "attachPdf" => MsgId::AskArgAttachPdf,
        "collectionKey" => MsgId::AskArgCollection,
        "identifiers" => MsgId::AskArgIdentifiers,
        "items" => MsgId::AskArgItems,
        "tags" => MsgId::AskArgTags,
        "fields" => MsgId::AskArgFields,
        "proposalId" => MsgId::AskArgProposalId,
        "authorName" => MsgId::AskArgAuthorName,
        "color" => MsgId::AskArgColor,
        "comment" => MsgId::AskArgComment,
        "id" => MsgId::AskArgId,
        "ids" => MsgId::AskArgIds,
        "page" => MsgId::AskArgPage,
        "pageLabel" => MsgId::AskArgPageLabel,
        "password" => MsgId::AskArgPassword,
        "paths" => MsgId::AskArgPaths,
        "position" => MsgId::AskArgPosition,
        "rects" => MsgId::AskArgRects,
        "text" => MsgId::AskArgPlainText,
        "type" => MsgId::AskArgType,
        "write_to_pdf" => MsgId::AskArgWriteToPdf,
        "content" => MsgId::AskArgContent,
        "dry_run" | "dryRun" => MsgId::AskArgDryRun,
        "excludeCacheData" => MsgId::AskArgExcludeCacheData,
        "asTextFiles" => MsgId::AskArgAsTextFiles,
        "backupFolder" => MsgId::AskArgBackupFolder,
        "in_place" => MsgId::AskArgInPlace,
        "include_bibliography" => MsgId::AskArgIncludeBibliography,
        "input_path" => MsgId::AskArgInputPath,
        "kind" => MsgId::AskArgKind,
        "locale" => MsgId::AskArgLocale,
        "output_path" | "outputPath" => MsgId::AskArgOutputPath,
        "style" => MsgId::AskArgStyle,
        "angle" => MsgId::AskArgAngle,
        "crop_box" => MsgId::AskArgCropBox,
        "deskew" => MsgId::AskArgDeskew,
        "dpi" => MsgId::AskArgDpi,
        "embed_in_pdf" => MsgId::AskArgEmbedInPdf,
        "groups" => MsgId::AskArgGroups,
        "index_fulltext" => MsgId::AskArgIndexFulltext,
        "languages" => MsgId::AskArgLanguages,
        "pages" => MsgId::AskArgPagesArgument,
        "expectedModified" => MsgId::AskArgExpectedModified,
        "expectedVersion" => MsgId::AskArgExpectedVersion,
        "find" => MsgId::AskArgFind,
        "maxChars" => MsgId::AskArgMaxChars,
        "offset" => MsgId::AskArgOffset,
        "overwrite" => MsgId::AskArgOverwrite,
        "confirm" => MsgId::AskArgConfirm,
        "trashItems" => MsgId::AskArgTrashItems,
        "automaticOnly" => MsgId::AskArgAutomaticOnly,
        "from" => MsgId::AskArgFromArgument,
        "to" => MsgId::AskArgTo,
        "limit" => MsgId::AskArgLimit,
        "query" => MsgId::AskArgQuery,
        "ascii" => MsgId::AskArgAscii,
        "format" => MsgId::AskArgFormat,
        "includeNotes" => MsgId::AskArgIncludeNotes,
        "includeSubcollections" => MsgId::AskArgIncludeSubcollections,
        "wholeLibrary" => MsgId::AskArgWholeLibrary,
        "filePath" => MsgId::AskArgFilePath,
        "newCollectionName" => MsgId::AskArgNewCollectionName,
        "duplicatePolicy" => MsgId::AskArgDuplicatePolicy,
        "bibliography" => MsgId::AskArgBibliography,
        "clusters" => MsgId::AskArgClusters,
        "uncited" => MsgId::AskArgUncited,
        "mode" => MsgId::AskArgMode,
        _ => return None,
    })
}

/// A field of a paper, named as the item pane names it.
fn field_name(name: &str, english: &str) -> String {
    if zn_i18n::is_english() {
        return english.to_owned();
    }
    let locale = zn_i18n::active_locale();
    if locale.as_str().starts_with("qps-") {
        return zn_i18n::pseudolocalize(english, zn_i18n::is_rtl());
    }
    zn_base::schema_l10n::field_label(locale.as_str(), name)
}

fn count(id: MsgId, n: u64) -> String {
    let text = format_int(n as i64);
    tp(id, n as i64, &[("count", Arg::Text(&text))])
}

/// `phrase` as the user reads it.
pub fn say(phrase: &Phrase) -> String {
    let fixed = |id: MsgId| t(id).to_string();
    let with = |id: MsgId, name: &str, value: &str| tf(id, &[(name, Arg::Text(value))]);
    match phrase {
        Phrase::As(text) => text.clone(),
        Phrase::Yes => fixed(MsgId::AskYes),
        Phrase::No => fixed(MsgId::AskNo),
        // A plugin's own words stay.
        Phrase::Tool {
            name,
            action,
            english,
        } => tool_message(name, action.as_deref()).map_or_else(|| english.clone(), fixed),
        Phrase::Argument { name, english } => {
            argument_message(name).map_or_else(|| english.clone(), fixed)
        }
        Phrase::Field { name, english } => field_name(name, english),
        Phrase::More => fixed(MsgId::AskMore),
        Phrase::MoreDetails(n) => count(MsgId::AskMoreDetails, *n as u64),
        Phrase::LookAtPages { pages, more: false } => {
            count(MsgId::AskLookAtPages, u64::from(*pages))
        }
        Phrase::LookAtPages { pages, more: true } => {
            count(MsgId::AskLookAtMorePages, u64::from(*pages))
        }
        Phrase::ReadAloudOnline => fixed(MsgId::AskReadOnline),
        Phrase::Paper => fixed(MsgId::AskPaper),
        Phrase::Pages => fixed(MsgId::AskPages),
        Phrase::LookedAtSoFar => fixed(MsgId::AskLookedSoFar),
        Phrase::LookedAtBy => fixed(MsgId::AskLookedBy),
        Phrase::Cost => fixed(MsgId::AskCost),
        Phrase::TooMuch => fixed(MsgId::AskTooMuch),
        Phrase::Later => fixed(MsgId::AskLater),
        Phrase::From => fixed(MsgId::AskFrom),
        Phrase::Voice => fixed(MsgId::AskVoice),
        Phrase::PageRange { first, last, total } => {
            let pages = match first == last {
                true => first.to_string(),
                false => format!("{first}\u{2013}{last}"),
            };
            match total {
                0 => pages,
                total => tf(
                    MsgId::AskPageOfTotal,
                    &[
                        ("pages", Arg::Text(&pages)),
                        ("total", Arg::Text(&total.to_string())),
                    ],
                ),
            }
        }
        Phrase::PageCount(n) => count(MsgId::AskPageCount, u64::from(*n)),
        Phrase::PictureCost { tokens, own } => {
            let id = match own {
                true => MsgId::AskCostOwn,
                false => MsgId::AskCostOther,
            };
            with(id, "tokens", &format_int(*tokens as i64))
        }
        Phrase::Room(tokens) => with(MsgId::AskRoom, "tokens", &format_int(*tokens as i64)),
        Phrase::AsksAgain(pages) => count(MsgId::AskAgain, u64::from(*pages)),
        Phrase::Place(from) => match from {
            SpeechFrom::Beginning => fixed(MsgId::AskPlaceBeginning),
            SpeechFrom::Section(title) => with(MsgId::AskPlaceSection, "title", title),
            SpeechFrom::Page(page) => with(MsgId::AskPlacePage, "page", &page.to_string()),
            SpeechFrom::Lines(line, None) => with(MsgId::AskPlaceLine, "line", &line.to_string()),
            SpeechFrom::Lines(first, Some(last)) => tf(
                MsgId::AskPlaceLines,
                &[
                    ("first", Arg::Text(&first.to_string())),
                    ("last", Arg::Text(&last.to_string())),
                ],
            ),
            SpeechFrom::Paragraph(name) => with(MsgId::AskPlaceParagraph, "name", name),
        },
        Phrase::ProviderCharges => fixed(MsgId::AskProviderCharges),
        Phrase::Group => fixed(MsgId::AskGroup),
        Phrase::EveryoneInGroup => fixed(MsgId::AskEveryoneInGroup),
        Phrase::RunPluginTool => fixed(MsgId::ChatPluginQuestion),
        Phrase::Plugin => fixed(MsgId::ChatPluginName),
        Phrase::PluginTool => fixed(MsgId::ChatPluginTool),
        Phrase::SentArgument(name) => with(MsgId::ChatPluginSentArg, "name", name),
        Phrase::Sent => fixed(MsgId::ChatPluginSent),
        Phrase::SentNothing => fixed(MsgId::ChatPluginSentNothing),
    }
}

/// Label and value lines.
pub fn say_lines(details: &[(Phrase, Phrase)]) -> Vec<(String, String)> {
    details
        .iter()
        .map(|(label, value)| (say(label), say(value)))
        .collect()
}
