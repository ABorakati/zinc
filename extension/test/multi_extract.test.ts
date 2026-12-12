// SPDX-License-Identifier: Apache-2.0

import { describe, expect, test } from "bun:test";
import { MAX_SEARCH_RESULTS, extractSearchResults } from "../src/multi_extract.ts";
import { parseHtml } from "./mini_dom.ts";

const SCHOLAR_URL = "https://scholar.google.com/scholar?q=numpy";

const SCHOLAR_HTML = `
<div id="gs_res_ccl_mid">
  <div class="gs_r gs_or gs_scl" data-cid="A1">
    <div class="gs_ggs gs_fl gs_or_ggsm">
      <a href="https://www.ncbi.nlm.nih.gov/pmc/articles/PMC7759/pdf/numpy.pdf"><span class="gs_ctg2">[PDF]</span> nih.gov</a>
    </div>
    <div class="gs_ri">
      <h3 class="gs_rt"><a href="https://www.nature.com/articles/s41586-020-2649-2">Array programming with NumPy</a></h3>
      <div class="gs_a">CR Harris, KJ Millman, SJ van der Walt&nbsp;- Nature, 2020 - nature.com</div>
    </div>
  </div>
  <div class="gs_r gs_or gs_scl">
    <div class="gs_ggs gs_fl gs_or_ggsm">
      <a href="https://example.org/book.html"><span class="gs_ctg2">[HTML]</span> from example.org</a>
    </div>
    <div class="gs_ri">
      <h3 class="gs_rt"><span class="gs_ctc"><span class="gs_ct1">[BOOK]</span><span class="gs_ct2">[B]</span></span> <a href="https://example.org/esl">The Elements of Statistical Learning</a></h3>
      <div class="gs_a">T Hastie, R Tibshirani, J Friedman&nbsp;- 2009 - Springer</div>
    </div>
  </div>
  <div class="gs_r gs_or gs_scl">
    <div class="gs_ri">
      <h3 class="gs_rt"><a href="https://example.edu/papers/hallmarks.pdf"><span class="gs_ctg2">[PDF]</span> Hallmarks of cancer: the next generation</a></h3>
      <div class="gs_a">D Hanahan, RA Weinberg&nbsp;- Cell, 2011 - Elsevier</div>
    </div>
  </div>
  <div class="gs_r gs_or gs_scl">
    <div class="gs_ri">
      <h3 class="gs_rt"><a href="https://doi.org/10.1016/j.cell.2011.02.013">Hallmarks of cancer: the next generation (journal)</a></h3>
      <div class="gs_a">D Hanahan - Cell, 2011 - cell.com</div>
    </div>
  </div>
  <div class="gs_r gs_or gs_scl">
    <div class="gs_ri">
      <h3 class="gs_rt"><span class="gs_ctc"><span class="gs_ct1">[CITATION]</span><span class="gs_ct2">[C]</span></span> Lecture notes on topology</h3>
      <div class="gs_a">J Munkres&nbsp;- 1975</div>
    </div>
  </div>
  <div class="gs_r gs_or gs_scl">
    <div class="gs_ri">
      <h3 class="gs_rt"><a href="https://www.nature.com/articles/s41586-020-2649-2">Array programming with NumPy</a></h3>
      <div class="gs_a">CR Harris - Nature, 2020 - nature.com</div>
    </div>
  </div>
  <div class="gs_r gs_pda"><h3 class="gs_rt"><a href="https://ads.example/">Not an organic result</a></h3></div>
</div>`;

describe("extractSearchResults: Google Scholar", () => {
	const items = extractSearchResults(parseHtml(SCHOLAR_HTML), SCHOLAR_URL);

	test("reads title, byline parts, and the right-hand [PDF] link", () => {
		expect(items[0]).toEqual({
			id: "r1",
			title: "Array programming with NumPy",
			authors: "CR Harris, KJ Millman, SJ van der Walt",
			venue: "Nature",
			year: "2020",
			url: "https://www.nature.com/articles/s41586-020-2649-2",
			pdfUrl: "https://www.ncbi.nlm.nih.gov/pmc/articles/PMC7759/pdf/numpy.pdf",
		});
	});

	test("strips [BOOK] / [PDF] tags from titles and ignores [HTML] side links", () => {
		expect(items[1]).toMatchObject({
			title: "The Elements of Statistical Learning",
			authors: "T Hastie, R Tibshirani, J Friedman",
			year: "2009",
		});
		expect(items[1]!.pdfUrl).toBeUndefined();
		// A venue slot holding only the year is not a venue.
		expect(items[1]!.venue).toBeUndefined();

		expect(items[2]).toMatchObject({
			title: "Hallmarks of cancer: the next generation",
			url: "https://example.edu/papers/hallmarks.pdf",
			pdfUrl: "https://example.edu/papers/hallmarks.pdf",
		});
	});

	test("derives a DOI identifier from a doi.org result link", () => {
		expect(items[3]).toMatchObject({ identifier: "10.1016/j.cell.2011.02.013", venue: "Cell" });
	});

	test("keeps citation-only rows without a URL, skips non-result rows, and de-duplicates", () => {
		expect(items[4]).toEqual({
			id: "r5",
			title: "Lecture notes on topology",
			authors: "J Munkres",
			year: "1975",
		});
		expect(items).toHaveLength(5);
		expect(items.map((i) => i.title)).not.toContain("Not an organic result");
	});
});

describe("extractSearchResults: PubMed", () => {
	const html = `
  <div class="search-results-chunk">
    <article class="full-docsum" data-rel-pos="1">
      <div class="docsum-wrap"><div class="docsum-content">
        <a class="docsum-title" href="/32940301/" data-article-id="32940301">Array <b>programming</b> with NumPy.</a>
        <div class="docsum-citation full-citation">
          <span class="docsum-authors full-authors">Harris CR, Millman KJ, van der Walt SJ.</span>
          <span class="docsum-journal-citation full-journal-citation">Nature. 2020 Sep;585(7825):357-362. doi: 10.1038/s41586-020-2649-2.</span>
          <span class="citation-part">PMID: <span class="docsum-pmid">32940301</span></span>
        </div>
      </div></div>
    </article>
    <article class="full-docsum" data-rel-pos="2">
      <div class="docsum-wrap"><div class="docsum-content">
        <a class="docsum-title" href="/12345678/">A second study of enzymes.</a>
        <div class="docsum-citation full-citation">
          <span class="docsum-authors short-authors">Doe J, et al.</span>
          <span class="docsum-journal-citation short-journal-citation">J Biol Chem. 2019 Jan 4;294(1):1-10.</span>
        </div>
      </div></div>
    </article>
  </div>`;

	test("extracts PMID, authors, and journal / year; the nested article and wrapper count once", () => {
		const items = extractSearchResults(
			parseHtml(html),
			"https://pubmed.ncbi.nlm.nih.gov/?term=numpy",
		);
		expect(items).toEqual([
			{
				id: "r1",
				title: "Array programming with NumPy.",
				authors: "Harris CR, Millman KJ, van der Walt SJ.",
				venue: "Nature",
				year: "2020",
				url: "https://pubmed.ncbi.nlm.nih.gov/32940301/",
				identifier: "PMID:32940301",
				itemType: "journalArticle",
			},
			{
				id: "r2",
				title: "A second study of enzymes.",
				authors: "Doe J, et al.",
				venue: "J Biol Chem",
				year: "2019",
				url: "https://pubmed.ncbi.nlm.nih.gov/12345678/",
				// No PMID element or data attribute: falls back to the result URL.
				identifier: "PMID:12345678",
				itemType: "journalArticle",
			},
		]);
	});
});

describe("extractSearchResults: arXiv", () => {
	test("/list/ pairs each <dt> with the following <dd>", () => {
		const html = `
    <dl id="articles">
      <dt><a href="/abs/2601.12345" title="Abstract" id="2601.12345">arXiv:2601.12345</a> [<a href="/pdf/2601.12345" title="Download PDF">pdf</a>]</dt>
      <dd><div class="meta">
        <div class="list-title mathjax"><span class="descriptor">Title:</span> Scaling laws for sparse models</div>
        <div class="list-authors"><span class="descriptor">Authors:</span> <a href="/a/doe_j_1">Jane Doe</a>, <a href="/a/roe_j_1">John Roe</a></div>
      </div></dd>
      <dt><a href="/abs/hep-th/9901001" title="Abstract">arXiv:hep-th/9901001</a></dt>
      <dd><div class="meta">
        <div class="list-title mathjax"><span class="descriptor">Title:</span> An old string theory note</div>
        <div class="list-authors"><span class="descriptor">Authors:</span> <a>A. Author</a></div>
      </div></dd>
    </dl>`;
		const items = extractSearchResults(parseHtml(html), "https://arxiv.org/list/cs.LG/new");
		expect(items).toEqual([
			{
				id: "r1",
				title: "Scaling laws for sparse models",
				authors: "Jane Doe, John Roe",
				year: "2026",
				url: "https://arxiv.org/abs/2601.12345",
				pdfUrl: "https://arxiv.org/pdf/2601.12345.pdf",
				identifier: "arXiv:2601.12345",
				itemType: "preprint",
			},
			{
				id: "r2",
				title: "An old string theory note",
				authors: "A. Author",
				year: "1999",
				url: "https://arxiv.org/abs/hep-th/9901001",
				pdfUrl: "https://arxiv.org/pdf/hep-th/9901001.pdf",
				identifier: "arXiv:hep-th/9901001",
				itemType: "preprint",
			},
		]);
	});

	test("/search/ reads li.arxiv-result and drops the version suffix from the id", () => {
		const html = `
    <ol class="breathe-horizontal">
      <li class="arxiv-result">
        <div class="is-marginless"><p class="list-title is-inline-block"><a href="https://arxiv.org/abs/2512.00042v2">arXiv:2512.00042</a>&nbsp;[<a href="https://arxiv.org/pdf/2512.00042v2">pdf</a>]</p></div>
        <p class="title is-5 mathjax">Diffusion <span class="search-hit mathjax">models</span> for graphs</p>
        <p class="authors"><span class="has-text-black-bis">Authors:</span> <a href="/a/lee">Ann Lee</a>, <a href="/a/chen">Bo Chen</a></p>
      </li>
      <li class="arxiv-result"><p class="title">No link here</p></li>
    </ol>`;
		const items = extractSearchResults(
			parseHtml(html),
			"https://arxiv.org/search/?query=diffusion&searchtype=all",
		);
		expect(items).toEqual([
			{
				id: "r1",
				title: "Diffusion models for graphs",
				authors: "Ann Lee, Bo Chen",
				year: "2025",
				url: "https://arxiv.org/abs/2512.00042",
				pdfUrl: "https://arxiv.org/pdf/2512.00042.pdf",
				identifier: "arXiv:2512.00042",
				itemType: "preprint",
			},
		]);
	});

	test("other arXiv pages yield nothing", () => {
		expect(extractSearchResults(parseHtml("<dl></dl>"), "https://arxiv.org/abs/2601.12345")).toEqual(
			[],
		);
	});
});

describe("extractSearchResults: Europe PMC", () => {
	const html = `
  <div class="result-list">
    <div class="result-row">
      <div class="title-section"><a class="title" href="/article/MED/32940301?searchResult=true">Array programming with NumPy.</a></div>
      <div class="authors">Harris CR, Millman KJ.</div>
      <div class="journal-year"><span class="journal">Nature</span> <span class="year">2020</span></div>
      <div class="links"><a href="/article/MED/32940301#free-full-text">Free full text</a> <a href="/article/PMC/PMC7759">PDF</a></div>
    </div>
    <div class="result-row">
      <div class="title-section"><a class="title" href="/article/PMC/PMC1234567">An open access trial</a></div>
      <div class="authors">Roe R.</div>
      <div class="journal-year"><span class="journal">PLoS One</span> <span class="year">2018</span></div>
    </div>
    <div class="result-row">
      <div class="title-section"><a class="title" href="/article/PPR/PPR987654">A preprint on protein folding</a></div>
      <div class="authors">Lee L.</div>
    </div>
  </div>`;

	test("maps MED, PMC, and PPR result links to identifiers and item types", () => {
		const items = extractSearchResults(
			parseHtml(html),
			"https://europepmc.org/search?query=numpy",
		);
		expect(items).toEqual([
			{
				id: "r1",
				title: "Array programming with NumPy.",
				authors: "Harris CR, Millman KJ.",
				venue: "Nature",
				year: "2020",
				url: "https://europepmc.org/article/MED/32940301",
				identifier: "PMID:32940301",
				itemType: "journalArticle",
			},
			{
				id: "r2",
				title: "An open access trial",
				authors: "Roe R.",
				venue: "PLoS One",
				year: "2018",
				url: "https://europepmc.org/article/PMC/PMC1234567",
				identifier: "PMC1234567",
				itemType: "journalArticle",
			},
			{
				id: "r3",
				title: "A preprint on protein folding",
				authors: "Lee L.",
				url: "https://europepmc.org/article/PPR/PPR987654",
				itemType: "preprint",
			},
		]);
	});
});

describe("extractSearchResults: limits and unsupported pages", () => {
	test("de-duplicates by identifier, then url, then title and caps the list", () => {
		const rows = Array.from(
			{ length: MAX_SEARCH_RESULTS + 20 },
			(_, i) =>
				`<div class="gs_r gs_or"><h3 class="gs_rt"><a href="https://example.org/p${i}">Paper ${i}</a></h3></div>`,
		).join("");
		const capped = extractSearchResults(parseHtml(rows), SCHOLAR_URL);
		expect(capped).toHaveLength(MAX_SEARCH_RESULTS);
		expect(capped[MAX_SEARCH_RESULTS - 1]!.id).toBe(`r${MAX_SEARCH_RESULTS}`);

		const sameTitle = `
      <div class="gs_r gs_or"><h3 class="gs_rt">Untitled study</h3></div>
      <div class="gs_r gs_or"><h3 class="gs_rt">untitled STUDY</h3></div>
      <div class="gs_r gs_or"><h3 class="gs_rt"><a href="https://a.example/x">Same page</a></h3></div>
      <div class="gs_r gs_or"><h3 class="gs_rt"><a href="https://a.example/x">Other title, same page</a></h3></div>`;
		expect(extractSearchResults(parseHtml(sameTitle), SCHOLAR_URL).map((i) => i.title)).toEqual([
			"Untitled study",
			"Same page",
		]);
	});

	test("returns an empty list for unknown hosts and invalid URLs", () => {
		const doc = parseHtml(SCHOLAR_HTML);
		expect(extractSearchResults(doc, "https://example.com/scholar")).toEqual([]);
		expect(extractSearchResults(doc, "not a url")).toEqual([]);
	});
});
