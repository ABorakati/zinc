# Bundled fonts

Every font here is under the SIL Open Font License 1.1; the licence for each family is in its `OFL-*.txt` file.

GPUI's cosmic-text renderer (Linux and the browser edition) does not apply variable-font axes, so a variable font always
draws at its default instance. The static Bold and Italic faces below give those platforms real bold and italic.

| File | Source |
| --- | --- |
| `*-Variable.ttf` | The projects' variable fonts, unmodified |
| `IBMPlexSans-Bold.ttf`, `IBMPlexSans-Italic.ttf` | IBM's official static faces from npm `@ibm/plex` 5.2.1 (`IBM-Plex-Sans/fonts/complete/woff`), unwrapped from WOFF to TTF without changing any table except the file checksum (`head.checkSumAdjustment`) |
| `SourceSans3-Regular.ttf`, `SourceSans3-Bold.ttf`, `SourceSans3-Italic.ttf` | Adobe's official static TTFs from npm `source-sans` 3.52.0 (`TTF/`), byte for byte (`SourceSans3-It.ttf` renamed) |
| `Inter-Bold.ttf`, `Inter-Italic.ttf`, `Inter-BoldItalic.ttf`, `Literata-Bold.ttf`, `Literata-Italic.ttf`, `SourceSerif4-Bold.ttf`, `SourceSerif4-Italic.ttf`, `Manrope-Regular.ttf`, `Manrope-Bold.ttf` | Instanced from the variable fonts with fontTools and subset to Latin, Greek and Cyrillic |
| `NotoSansArabic-*.ttf`, `NotoSansHebrew-*.ttf` | Noto Sans Arabic and Hebrew from google/fonts, instanced and subset to their scripts |

IBM Plex ("Plex") and Source Sans ("Source") declare Reserved Font Names, and the OFL does not allow a modified font
(subset or instanced) to keep a Reserved Font Name. So never subset or instance those two families: ship the
publishers' own files. The other families declare no Reserved Font Name.
