# Read Aloud

Zinc can read a PDF to you, shading the sentence and marking the word (or line) as it goes. It is written for papers: mathematics and chemical formulas are spelled out, and running headers, page numbers, citation markers and the reference list are skipped. Text that you cannot see on the page, such as white letters on white paper, is left out.

Read Aloud works in both **PDF View** and **Reading View** of the [reader](reader.md), across desktop (macOS, Windows, and Linux) and **Zinc Web** (using your browser's built-in voices).

## Start and stop

- Click the **Read aloud** button (the speech bubble) in the reader's toolbar, or press `Ctrl+Shift+Space`. Reading starts where you stopped last time if that place is on screen, otherwise at the top of the current page. It starts at once, however long the document: Zinc prepares the text a couple of pages at a time, a little ahead of the voice.
- To read from a particular line, click the line while the bar is open; reading moves there straight away, from the start of that line. (Dragging still selects text as usual.)
- To start at an exact word, select it (and more if you like) and click **Read from here** in the bar that appears over the selection. This works with the bar closed, too.
- Press `Ctrl+Shift+Space` again to pause and to carry on.
- Close the bar with its **×** or `Esc`. Zinc remembers the place for each document.

The bar under the toolbar has:

| Control | Action |
|---|---|
| Previous / next sentence (`Alt+Shift+Left`, `Alt+Shift+Right`) | Move by a sentence. After starting partway through a sentence, previous goes back to the start of it. |
| Play / pause | Start or pause reading. A turning circle means the voice is getting ready (online voices take a moment for the first sentence). |
| − and + | Reading speed, from 0.5× to 3×. |
| Voice menus | Three menus: who provides the voice (**System voices**, Kokoro, Azure Speech…), its language ("English (UK)"), and the voice. Picking a provider or language switches to its best voice at once; the third menu lists that provider's other voices in that language. Providers whose voices speak any language, such as OpenAI, have no language menu. |
| Status | The page being read ("Page 4 of 30"), or what went wrong. |
| Autoscroll | Scrolls the pages so the line being read stays in view. Click to switch it off, for example to look at another page while listening. |
| Settings | Opens **Settings › Read Aloud**. |

`Alt+Shift+Down` goes to the next paragraph and `Alt+Shift+Up` to the start of the paragraph. All these shortcuts can be changed in **Settings › Shortcuts**. With **Autoscroll** on, the pages follow the reading line by line, keeping the line about a third of the way down the window; with it off you can scroll freely while listening.

## How it sounds

Zinc gives the voice a whole paragraph at a time (or as much of it as fits), not one line or sentence, so the voice joins sentences with its own pauses and intonation instead of starting each one afresh. Headings are read on their own. Between paragraphs there is a short pause. The sentence being read is still shaded on its own.

With online voices the first piece after you start or move is kept short, so you hear it sooner.

## Voices

Choose the voice in the bar or in **Settings › Read Aloud › Voice**: first who provides it, then the language, then the voice (**Play sample** lets you hear it first).

| Provider | What you need | Marking | Where the text goes |
|---|---|---|---|
| **System voices** (macOS, Windows, Linux, Zinc Web) | **macOS & Windows:** nothing (on macOS, add Premium/Enhanced voices in System Settings › Accessibility › Spoken Content › System voice › Manage voices). **Linux:** Speech Dispatcher (`spd-say`, pre-installed on Ubuntu, Pop!_OS, Fedora, and GNOME) or `espeak-ng`. **Zinc Web:** your browser's built-in voices (`window.speechSynthesis`). | word (macOS & Web) / sentence (Windows & Linux) | stays on your computer (or your browser's voice service) |
| **Kokoro** | A [Kokoro-FastAPI](https://github.com/remsky/Kokoro-FastAPI) server running on your computer (by default at `http://localhost:8880/v1`). It is free and sounds natural. | line | stays on your computer (or the computer you point it at) |
| **OpenAI-compatible server** | The address of any server that offers OpenAI's speech API: LM Studio, Chatterbox, Orpheus, a Piper bridge, or a proxy. Add a key only if the server asks for one. | line | the server you name |
| **OpenAI** | An API key from platform.openai.com. | line | OpenAI |
| **Azure Speech** | The key and region of an Azure Speech resource. Hundreds of neural voices in many languages. | line | Microsoft |
| **Speechify** | An API key from Speechify. | word | Speechify |

On minimal Linux installations without Speech Dispatcher, install `speech-dispatcher` (`spd-say`) or `espeak-ng` to enable System voices — or set up Kokoro or an online provider on any desktop platform for higher-quality neural voices.

To set up a provider, switch it on in **Settings › Read Aloud**, fill in its address, region or model if it has them, paste the key and click **Save key**, then **Test**. Keys are kept in the system keychain (Windows Credential Manager, macOS Keychain); on Linux in a file only you can read. They are never written to Zinc's settings file. **Voices** lets you type voice names for servers that cannot list their own.

Online voices cost money per character with most providers, and the text you listen to is sent to them. Zinc fetches the next paragraph while one is being read, so there is no long gap between them.

## Mathematics and chemistry

Zinc rewrites what it reads before handing it to the voice, so any voice benefits:

| Written | Read as |
|---|---|
| E = mc² | E equals m c squared |
| x₁ + x₂ ≤ 2 | x sub 1 plus x sub 2 is less than or equal to 2 |
| ∀x ∈ A, a ≠ b | for all x in A, a is not equal to b |
| Aᵀ, A⁻¹, √2 | A transpose, A inverse, the square root of 2 |
| σ−1, f ∘ g, x₁ · · · xₙ | sigma inverse, f composed with g, x 1 dot dot dot x n |
| ∫, ∑, ∂, ∇, ∞ | the integral, the sum, partial, nabla, infinity |
| 𝐱, ℝ (styled letters) | x, R |
| H₂O, Ca(OH)₂ | H 2 O, C A O H 2 |
| SO₄²⁻, ¹⁴C | S O 4 2 minus, C 14 |
| CuSO₄·5H₂O | C U S O 4 dot 5 H 2 O |
| 2 H₂ + O₂ → 2 H₂O | 2 H 2 plus O 2 yields 2 H 2 O |
| 37 °C, 5 μm, ~10 | 37 degrees Celsius, 5 micrometres, approximately 10 |

Equations set on a line of their own can be read symbol by symbol (**Read it**), announced as "Equation 3.2" (**Say "Equation"**), or skipped (**Skip**), in **Settings › Read Aloud › Displayed equations**. Ordinary words that look like formulas (In, As, CO, DNA, NaN, HeLa) are left alone.

What Zinc cannot do yet: PDFs keep only the characters of an equation, not its layout, so fractions, roots and stacked limits come out as a flat row of symbols. Very complex displayed equations are better announced than read.

### Pronunciations

**Settings › Read Aloud › Pronunciations** has the voice say a word or phrase differently: "et al." as "and colleagues", "SARS-CoV-2" as "sars cov two", an abbreviation in full. Rules apply to whole words and ignore capitals unless you tick **Match case**. **Pattern** treats the text as a regular expression; `$1` in the spoken text repeats the first group in brackets.

## Other settings

All in **Settings › Read Aloud**:

| Setting | Default |
|---|---|
| Speed | 1× |
| Spell chemical formulas | On |
| Skip citation markers ([12], (Smith et al., 2020), superscript numbers) | On |
| Stop at the reference list | On |
| Say links as "link" | On |
| Highlight the sentence | On |
| Underline the word (the line, for voices that cannot say when each word starts) | On |
| Autoscroll | On |

## Limits

- Scanned PDFs without a text layer have nothing to read until you [recognise their text](reader.md#scanned-pages).
- macOS system voices, browser voices in Zinc Web, and Speechify report exact word positions. Windows and Linux system voices highlight by sentence, while other desktop providers estimate timing from audio pauses and mark the line being read.
- PDFs keep the letters of a subscript or power but not always whether they were raised or lowered, so "pᵏ" can come out as "p k".
