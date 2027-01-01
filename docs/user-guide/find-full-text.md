# Find Full Text

Find Full Text looks for a PDF of an item and attaches it to your library. It tries your enabled open-access sources first, and if no open-access PDF is available and you have configured an institution or library proxy, it checks through your library's subscription access.

## Running it

| From | How |
|---|---|
| Item list | Select one or more items, right-click, and choose **Find full text**. When institutional access or a library proxy is configured, **Find PDF via library sign-in** also appears here. |
| Item pane | Click **Find full text** in the header when the item has no PDF, or open the **⋯** menu (or the **Attachments** section header) for **Find Full Text** and **Find PDF via library sign-in**. |
| Item cards | Use the quick **Find full text** action on cards without a PDF. |
| Automatically | Enable **Settings > General > Adding items > Automatically attach associated PDFs** to run Find Full Text when adding or importing items. |

These actions apply to regular items (not attachments, notes, or annotations) and are hidden in the Trash. Find Full Text requires the Zinc desktop app (it is not available in the browser edition).

Progress and results are shown as notifications while lookups run (for example, how many PDFs were added, whether an item already has a PDF, or when **Library sign-in required** indicates the publisher needs an institutional session).

## Institutional access (Library SSO, OpenAthens, Shibboleth, EZproxy)

Open-access sources work out of the box (except Unpaywall, which asks for an email address). To use your university or hospital library's subscriptions:

1. Open **Settings > Find Full Text**.
2. Under **Institutional Access > Institution & Library SSO**, type your institution's name into the search box. Built-in university presets filter as you type; click **Search online** (or press **Enter**) to search the global SeamlessAccess federation as well.
3. Click a result to fill in its known sign-in methods (**OpenAthens**, **Shibboleth**, **EZproxy**).
4. If your institution is not listed—or if you want to customize a method—fill in any of the fields directly and click **Save**:
   - **OpenAthens domain** — your institution's OpenAthens domain (for example, `kcl.ac.uk`).
   - **Shibboleth / SAML entity ID** — your institution's Shibboleth Identity Provider URL (for example, `https://idp.example.edu/idp/shibboleth`).
   - **Library proxy (EZproxy) address** — an EZproxy login URL (for example, `https://login.ezproxy.example.edu/login?url=`) or a Zotero-style proxy pattern (for example, `%h.ezproxy.example.edu/%p`). Configured proxy and resolver hosts may be on your local network (such as a campus or hospital intranet).
5. Click **Sign in to library…** to open a sign-in tab inside Zinc, sign in with your university account so your library session is saved, and click **Done** when finished.

Click **Clear** at any time to remove your selected institution.

### Browser-detected proxy rules

If you want host-specific Zotero proxy rules or automatic proxy detection from the Browser Connector, click **Manage browser-detected proxies…** under **Library proxy (EZproxy) address** (or open **Settings > General > Proxies**). Find Full Text checks both your browser proxy rules and your configured institution. Configured proxy and OpenURL resolver hosts may be on the local network (for example, an institutional campus network or VPN).

### Signing in for an item

When a publisher requires an interactive library login (such as campus SSO, two-factor authentication, or a publisher paywall):

1. Choose **Find PDF via library sign-in** from the item's right-click menu, the item pane **⋯** menu, or the **Attachments** section.
2. Zinc opens the article in an embedded web tab routed through your institution's OpenAthens redirector, EZproxy, Shibboleth session, or proxy rule.
3. Sign in with your institutional account if prompted. Zinc keeps a persistent sign-in profile across tabs on Windows, macOS, and Linux, so you normally only need to sign in when your session expires.
4. Once the publisher page offers or displays the PDF, Zinc downloads it using your active session, verifies that it is a valid PDF, attaches it to the item, and closes the tab.

If a page needs an extra click before showing its PDF link, click **Try again** in the tab toolbar after navigating, or click **Open in Browser** to view the page in your default browser. Session cookies are never written to Zinc's log files.

## Open-access sources

Zinc uses these sources when you click **Find Full Text**, when you save a paper from the browser with the Zinc or the Zotero Connector and the page has no PDF that can be downloaded, and when an assistant adds papers with their PDFs. In the last two cases nobody watches, so Zinc does not search by title and takes from a web page only the PDF that the page names as its own.

Configure open-access lookup order and optional API credentials under **Settings > Find Full Text > Open-Access Sources**:

| Setting | Notes |
|---|---|
| **Sources** | Toggle individual sources (OpenAlex, Europe PMC, bioRxiv and medRxiv, PubMed Central, arXiv, Unpaywall, Semantic Scholar, CORE, and Item page) on or off, and use **Up** / **Down** to change which sources are tried first. |
| **Unpaywall email** | Sent with Unpaywall lookups as requested by Unpaywall's terms. Leave blank to skip Unpaywall. |
| **Semantic Scholar API key** | Optional. Adding a key helps avoid rate limits on Semantic Scholar lookups. |
| **CORE API key** | Optional. Used to search CORE when public access is rate-limited. |

## Retrieve Metadata is separate

Find Full Text starts from an item and finds a PDF. The opposite—starting from a PDF and finding its bibliographic metadata—is **Retrieve Metadata for PDF**; see [Adding items](adding-items.md#retrieve-metadata-for-pdf).

See [Troubleshooting](troubleshooting.md) if lookups fail, and [Logs and reports](logs-and-reports.md) for the app's logs.
