# Research track: Project and crate name availability

Read-only fact-check of the Gemini-drafted specs, run on 2026-11-29 against primary sources.
Each decision-critical finding was then re-checked by an independent skeptic agent;
its verdict and any correction are shown under the finding. Findings are research notes,
not decisions: the decisions are in the specs.

## Summary

All checks run live on 2026-11-29. The draft's "clean on crates.io" claim holds for all 8 names and every sub-crate name checked, but "clean" stops at crates.io: several names collide on other registries or with existing projects.

Per-name table (taken = registered/exists, free = 404 / no record):

| name | len | crates.io (+ -core) | GitHub handle | GitHub repos (total / exact-name in top 100) | npm | PyPI | brew | .dev / .io / .sh / .ai | main collision |
|---|---|---|---|---|---|---|---|---|---|
| munshi | 6 | free | taken (empty account, 2015) | 1321 / 39 | TAKEN (munshi 1.0.2, 2021) | free | free | taken / taken / free / taken | common surname and title; several "Munshi" AI assistants already exist |
| daromadar | 9 | free | free | 0 / 0 | free | free | free | free / free / free / free | none found |
| nuqta | 5 | free | taken (empty, 2016) | 184 / 38 | free | free (but nuqta-ocr 0.3.0 exists) | free | taken / taken / free / taken | Nuqta OCR (Arabic OCR model, 22 stars, active); "nuqta/nukta" is a script diacritic |
| qurb | 4 | free | taken (empty, 2023) | 1617 / 3 | free | free | free | free / taken / free / taken | QurbSpace: active Rust project (32 stars) shipping a binary named `qurb` and unpublished crates named `qurb-*` |
| suraagh | 7 | free | free | 2 / not checked | free | free | free | free / free / free / free | none found |
| zaamin | 6 | free | taken (personal, active 2026) | 21 / 5 | free | free | free | free / free / free / free | Uzbek place name (Zaamin/Zomin); all repos 0 stars |
| silsila | 7 | free | taken (6 repos, active 2026) | 632 / 48 | TAKEN (0.0.1, 2024) | TAKEN (0.0.1, 2024) | free | taken / taken / free / taken | npm + PyPI placeholder "Agent framework for MCP built on Temporal"; Sufi term; 640-star "silsilah" repo |
| tijori | 6 | free | taken (empty, 2018) | 131 / 60 | free | TAKEN (0.1.0, 2025) | free | taken / taken / free / taken | Tijori Finance (Indian investment platform, 100k+ installs); many small "Tijori" vault/password projects |

Also free on crates.io: munshid, munshi-cli, daromadard, daromadar-cli.

Head-to-head, app name:
- munshi: 6 letters, easy to type and say, `munshi` / `munshid` are short. But npm name is gone, three of four domains are gone, the GitHub handle is gone, and search is crowded by a surname/title plus at least five existing "Munshi" AI-assistant repos (one an on-premise private AI assistant, one an org called munshi-ai pushed today).
- daromadar: free on every registry, handle and domain checked, zero GitHub repos, so search is uncontested. Costs: 9 letters, alternating a/o vowels invite misspelling (daramadar, daromdar, darumadar), and the daemon name `daromadard` is awkward to read and type.
- Verdict: daromadar wins on availability and uniqueness; munshi wins on ergonomics. If munshi is kept, it cannot own npm or the main domains and will not be findable by name alone.

Head-to-head, vector library:
- qurb: 4 letters, meaning "nearness / proximity" fits nearest-neighbour search, crate and qurb-core free, npm and PyPI free, qurb.dev and qurb.sh free. Risk: QurbSpace is an active Rust project in the same ecosystem whose CLI binary is `qurb` and whose workspace crates are `qurb-cli`, `qurb-engine`, `qurb-storage`, `qurb-sync` and others. None are on crates.io yet, so whoever publishes first takes the prefix.
- nuqta: 5 letters, crate free, npm and PyPI free. Risk: Nuqta OCR already uses the name in ML (PyPI nuqta-ocr 0.3.0, 22 stars, pushed 2026-11-19), 38 exact-name repos, three of four domains taken, and the "nukta" spelling variant splits search.
- Verdict: qurb is the better fit and has more free namespace, provided the library ships no binary called `qurb` and the crate name is reserved soon. Neither is fully clean.

Not done: pdftoppm was not installed. This agent is read-only and the session is in plan mode. It is not on PATH; Homebrew is present at /usr/local/bin/brew, and the Homebrew `poppler` formula (26.11.0) lists `pdftoppm` among its executables.

## Findings

### Q1 — Draft: all candidate names are "clean on crates.io".

- **Verdict:** confirmed (confidence high)

GET https://crates.io/api/v1/crates/<name> returned an errors body for every name, e.g. {"errors":[{"detail":"crate `munshi` does not exist"}]}. Same result for daromadar, nuqta, qurb, suraagh, zaamin, silsila, tijori; for all eight "<name>-core"; and for munshid, munshi-cli, daromadard, daromadar-cli. crates.io search (?q=<name>) returned total 0 for seven names; "zaamin" returned one unrelated hit, uzgeocoder 0.6.0 ("Offline reverse geocoder for Uzbekistan"), which matches on keyword only. crates.io treats hyphen and underscore as the same name, so the -core checks also cover _core.

**Spec impact proposed:** Keep the claim but date it and scope it: "free on crates.io as of 2026-11-29 (crate, -core, and for the app also d / -cli)". Add that this says nothing about npm, PyPI, GitHub or domains.

Sources: https://crates.io/api/v1/crates/munshi; https://crates.io/api/v1/crates/daromadar; https://crates.io/api/v1/crates/nuqta; https://crates.io/api/v1/crates/qurb; https://crates.io/api/v1/crates/suraagh; https://crates.io/api/v1/crates/zaamin; https://crates.io/api/v1/crates/silsila; https://crates.io/api/v1/crates/tijori; https://crates.io/api/v1/crates?q=zaamin&per_page=10

### Q2 — Is "qurb" a clean name for the vector library?

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Free: crates.io qurb and qurb-core, npm, PyPI, Homebrew formula and cask (all 404). Taken: GitHub user "qurb" (personal account, 0 public repos, created 2023-06-11). GitHub name search total_count 1617, but that is mostly "qurban" substrings; only 3 repos in the top 100 are named exactly qurb (max 2 stars). The real collision is saqibsiddiq/QurbSpace: Rust, 32 stars, pushed 2026-11-26, "Private sync between your phone and computer. Files go device to device, end-to-end encrypted, with no cloud of ours." Its crates/qurb/Cargo.toml declares name = "qurb-cli" with [[bin]] name = "qurb", and depends on qurb-engine, qurb-keys, qurb-peer, qurb-mailbox, qurb-relay, qurb-signal, qurb-storage, qurb-sync, qurb-watcher. README documents `qurb init`, `qurb pair`, `qurb join`, `qurb run`. None of those crate names exist on crates.io today (checked 12 of them plus qurbd). Web: several consumer apps named Qurb (a Muslim marriage app, a Product Hunt location app, an App Store lifestyle app from QURB L.L.C-FZ).

**Spec impact proposed:** If qurb is adopted: record the QurbSpace collision in the naming section, do not ship any binary named `qurb` from the vector library, and avoid the sub-crate names QurbSpace already uses locally (qurb-engine, qurb-storage, qurb-sync, qurb-keys, qurb-peer, qurb-relay, qurb-signal, qurb-mailbox, qurb-watcher, qurb-cli). Reserve the crate name early, since the other project could publish first.

Sources: https://crates.io/api/v1/crates/qurb; https://api.github.com/users/qurb; https://api.github.com/search/repositories?q=qurb+in:name&sort=stars&order=desc&per_page=100; https://github.com/saqibsiddiq/QurbSpace; https://raw.githubusercontent.com/saqibsiddiq/QurbSpace/main/crates/qurb/Cargo.toml; https://raw.githubusercontent.com/saqibsiddiq/QurbSpace/main/Cargo.toml; https://registry.npmjs.org/qurb; https://pypi.org/pypi/qurb/json; https://www.producthunt.com/products/qurb

### Q3 — Is "nuqta" a clean name for the vector library?

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Free: crates.io nuqta and nuqta-core, npm, PyPI (exact name), Homebrew. Taken: GitHub user "nuqta" (name "Nuqta Designs", 0 repos, created 2016-10-10, not updated since). GitHub name search total_count 184, with 38 exact-name repos in the top 100 (all 0 to 1 stars; one is "a small x86 operating system from scratch"). Top hit is SalahAlHaismawi/nuqta-ocr, 22 stars, pushed 2026-11-19: "Nuqta OCR: open-source Arabic OCR model with faithful tashkeel. #1 on KITAB-Bench and Misraj-DocOCR". PyPI has nuqta-ocr 0.3.0 ("open 0.8B and 4B models") and a third-party GUI repo exists (hadi4172/nuqta-ocr-gui). Wikipedia: "The nuqta, sometimes also spelled nukta ... is a diacritic mark", so the word has a spelling variant and a script-related meaning that dominates search. A separate "Nukta" AI content platform (nukta.com) also appears in results.

**Spec impact proposed:** If nuqta is kept: note that it shares a name with an active ML project (Nuqta OCR) and that nuqta/nukta spelling drift will split search. Prefer qurb unless the QurbSpace collision is judged worse.

Sources: https://crates.io/api/v1/crates/nuqta; https://api.github.com/users/nuqta; https://api.github.com/search/repositories?q=nuqta+in:name&sort=stars&order=desc&per_page=100; https://pypi.org/pypi/nuqta-ocr/json; https://en.wikipedia.org/api/rest_v1/page/summary/Nuqta; https://registry.npmjs.org/nuqta; https://pypi.org/pypi/nuqta/json

### Q4 — Is "munshi" a clean name for the app?

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Free: crates.io munshi, munshi-core, munshid, munshi-cli; PyPI; Homebrew. Taken: npm "munshi" 1.0.2 by squikjs, "Importing packages in vanilla javascript, from unpkg, made simple.", created 2021-10-12, last modified 2022-05-10 (looks dormant). GitHub user "munshi" exists (0 public repos, created 2015-11-28). GitHub name search total_count 1321, largely because Munshi is a surname; 39 exact-name repos in the top 100. Same-category collisions: poojithdevan4D/Munshi "Private AI assistant for Indian Chartered Accountant firms, runs entirely on-premise with zero internet calls."; munshi-ai/Munshi "sovereign multilingual AI writing assistant" (pushed 2026-11-29); binit2-1/munshi "AI as a manager for small scale businesses"; varungarg6781/munshi "AI voice assistant"; mayJag/munshi personal finance tracker. All have 3 stars or fewer. Web: a WhatsApp HR chatbot called Munshi is listed on G2, plus a "Smart Munshi" billing app. Wikipedia describes Munshi as a "Title from the Indian subcontinent".

**Spec impact proposed:** Replace "clean" with: crates.io free; npm taken; GitHub handle taken; .dev/.io/.ai taken; multiple small AI-assistant projects already use the name. If the name stays, plan a distinct GitHub org and domain and do not plan an npm package called munshi.

Sources: https://crates.io/api/v1/crates/munshi; https://registry.npmjs.org/munshi; https://api.github.com/users/munshi; https://api.github.com/search/repositories?q=munshi+in:name&sort=stars&order=desc&per_page=100; https://g2.com/products/munshi-munshi/reviews; https://en.wikipedia.org/api/rest_v1/page/summary/Munshi

### Q5 — Is "daromadar" available as the alternative app name?

- **Verdict:** confirmed (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Every check came back empty. crates.io: daromadar, daromadar-core, daromadard, daromadar-cli all "does not exist". GitHub user: {"message":"Not Found"}. GitHub name search: total_count 0. npm: {"error":"Not found"}. PyPI: {"message":"Not Found"}. Homebrew formula and cask: 404. DNS: no NS, A or SOA for .dev, .io, .sh, .ai, .com; RDAP 404 for .dev, .io, .sh, .ai. Web search for the word found no app or product. Rekhta dictionary lists "daar-o-madaar" with glosses "dependence, reliance, reconciliation, settlement"; the single-word spelling "daromadar" has no Wiktionary entry (404), so it is effectively a coined token.

**Spec impact proposed:** Record daromadar as the only candidate that is free on every surface checked. Note the ergonomic cost: 9 characters and a daemon name of `daromadard`; consider a short binary alias if adopted.

Sources: https://crates.io/api/v1/crates/daromadar; https://api.github.com/users/daromadar; https://api.github.com/search/repositories?q=daromadar+in:name&sort=stars&order=desc&per_page=5; https://registry.npmjs.org/daromadar; https://pypi.org/pypi/daromadar/json; https://pubapi.registry.google/rdap/domain/daromadar.dev; https://rdap.identitydigital.services/rdap/domain/daromadar.ai; https://rekhtadictionary.com/meaning-of-daar-o-madaar

### Q6 — Is "silsila" clean for the graph memory library?

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** weakened

Free: crates.io silsila and silsila-core; Homebrew. Taken on npm: silsila 0.0.1, "Agent framework for MCP built on Temporal (WIP)", maintainer saqadri, repository git+https://github.com/saqadri/mcp-agent.git, published 2024-12-24 and untouched since. Taken on PyPI: silsila 0.0.1, "Agent framework for Model Context Protocol (MCP) built on temporal", single release uploaded 2024-12-24. Both look like one-version placeholders, but they are in the same domain (AI agents, durable workflows). GitHub user "silsila" exists (6 public repos, updated 2026-09-29). Name search total_count 632; 48 exact-name repos in the top 100; top result is nafiesl/silsilah (640 stars, genealogy app, different spelling). Wikipedia: "Silsila is an Arabic word meaning chain, link, connection", used for Sufi lineage. silsila.dev, .io and .ai are registered.

**Spec impact proposed:** Change "clean" to "free on crates.io only". State that npm and PyPI are held by an agent-framework placeholder, so any future JS or Python bindings need a different package name (for example silsila-rs or a scoped name).

**Skeptic correction:** silsila is free on crates.io (silsila and silsila-core return 404) and on Homebrew. npm and PyPI are both held by silsila 0.0.1, an MCP/Temporal agent-framework placeholder. The npm record shows maintainer saqadri, repository git+https://github.com/saqadri/mcp-agent.git, and its only version was created 2024-12-24. The GitHub handle silsila exists. silsila.dev, silsila.ai and silsila.com have DNS records. silsila.io has NXDOMAIN and no NS, although RDAP returned 200, so it is probably registered but undelegated. silsila.sh has no DNS. 'Registered' is therefore correct for .dev, .io and .ai, but only on the strength of RDAP for .io.

<details><summary>Skeptic evidence</summary>

Live checks confirmed the crates.io 404s, the npm description 'Agent framework for MCP built on Temporal (WIP)', the 0.0.1 dist-tag, the maintainer and repository URL, and the PyPI summary 'Agent framework for Model Context Protocol (MCP) built on temporal', version 0.0.1. github.com/silsila returns 200 with title 'silsila · GitHub'. I confirmed the core claims. I downgraded it because I could not verify the PyPI upload date (2024-12-24), the 6 public repos or 2026-09-29 update date (rate-limited), the nafiesl/silsilah 640-star figure, or the Wikipedia quote. The domain wording also needs the .io nuance above.

</details>

Sources: https://crates.io/api/v1/crates/silsila; https://registry.npmjs.org/silsila; https://pypi.org/pypi/silsila/json; https://api.github.com/users/silsila; https://api.github.com/search/repositories?q=silsila+in:name&sort=stars&order=desc&per_page=100; https://en.wikipedia.org/api/rest_v1/page/summary/Silsila

### Q7 — Is "tijori" clean for the secret vault library?

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Free: crates.io tijori and tijori-core; npm; Homebrew. Taken on PyPI: tijori 0.1.0, "A Python library to scrape financial data from Tijori Finance for analysis with LLMs.", author Phanindra Parashar, one release 2025-01-16, homepage still the template URL https://github.com/yourusername/phanindraparashar-tijori. GitHub user "tijori" exists (0 repos, created 2018-09-18). Name search total_count 131 with 60 exact-name repos in the top 100, several in the same category: pantharshit007/tijori "secure environment variables manager", NakliTechie/Tijori "Browser-native password vault", HarshNandwani/Digital-Tijori (29 stars, Android credential store), PaliwalSparsh/tijori "User maintained encrypted cookies". Brand: Tijori Finance is an Indian investment research platform with an Android app listed at 100k+ installs and a Zerodha association; LaZZy0v0/tijori-finance-mcp has 15 stars. tijori.dev, .io, .ai are registered.

**Spec impact proposed:** Change "clean" to "free on crates.io and npm; PyPI taken; name is an established Indian fintech brand and a popular name for small vault projects". Flag for a trademark look before public release.

Sources: https://crates.io/api/v1/crates/tijori; https://pypi.org/pypi/tijori/json; https://api.github.com/users/tijori; https://api.github.com/search/repositories?q=tijori+in:name&sort=stars&order=desc&per_page=100; https://www.tijorifinance.com/faq/; https://zerodha.com/z-connect/business-updates/new-on-tijori

### Q8 — Is "zaamin" clean for the durable execution library?

- **Verdict:** confirmed (confidence high)

Free: crates.io zaamin and zaamin-core, npm, PyPI, Homebrew. No DNS records for zaamin.dev/.io/.sh/.ai, and RDAP returned 404 for all four; zaamin.com is registered. GitHub user "zaamin" is taken by an individual (name "Zaamin Ashraf", 0 public repos, updated 2026-07-24). Name search total_count 21, 5 exact-name repos, all 0 stars; one is "A secure data portal with encryption and security". Wikipedia treats Zaamin as a disambiguation page: "Zaamin or Zomin may refer to: Zaamin National Park, a nature preserve in Uzbekistan; Zomin District ...; FK Zaamin". No software or AI product by this name appeared in web search. No Wiktionary entry (404).

**Spec impact proposed:** None beyond dating the claim. Optionally note the double-a spelling risk (zamin, zaamin, zamen) and the Uzbek place-name overlap in search.

Sources: https://crates.io/api/v1/crates/zaamin; https://api.github.com/users/zaamin; https://api.github.com/search/repositories?q=zaamin+in:name&sort=stars&order=desc&per_page=5; https://registry.npmjs.org/zaamin; https://pypi.org/pypi/zaamin/json; https://en.wikipedia.org/api/rest_v1/page/summary/Zaamin; https://rdap.identitydigital.services/rdap/domain/zaamin.io

### Q9 — Is "suraagh" (the placeholder being replaced) clean?

- **Verdict:** confirmed (confidence high)

Free everywhere checked: crates.io suraagh and suraagh-core, GitHub user (404), npm, PyPI, Homebrew. No NS, A or SOA records for .dev, .io, .sh, .ai or .com; RDAP 404 for .dev, .io, .sh, .ai. GitHub name search total_count 2: Muhammad-Dawood-Zulfiqar/SuraaghProject (1 star, Java) and Anousha1846/suraagh-dossier (0 stars, a detective game storefront). No Wiktionary entry (404); no product found by web search.

**Spec impact proposed:** None. For the record, the placeholder being dropped is cleaner on availability than either replacement; the reason to replace it is spelling (double a, gh) rather than collisions.

Sources: https://crates.io/api/v1/crates/suraagh; https://api.github.com/users/suraagh; https://api.github.com/search/repositories?q=suraagh+in:name&sort=stars&order=desc&per_page=5; https://registry.npmjs.org/suraagh; https://pypi.org/pypi/suraagh/json; https://pubapi.registry.google/rdap/domain/suraagh.dev

### Q10 — Domain status for <name>.dev / .io / .sh / .ai.

- **Verdict:** new_info (confidence medium)

From dig NS/A/SOA plus RDAP (Google registry for .dev, Identity Digital for .io/.sh/.ai). Registered: munshi.dev, munshi.io, munshi.ai (NS buy.ns1ai.com / sell.ns1ai.com, a for-sale parking pattern); nuqta.dev, nuqta.io, nuqta.ai (afternic NS, for sale); qurb.io (RDAP 200), qurb.ai (registered 2026-08-05, expires 2028-08-05); silsila.dev, silsila.io (RDAP 200 although dig showed no NS), silsila.ai; tijori.dev, tijori.io, tijori.ai. No record found (RDAP 404 and empty DNS): every .sh for all eight names; qurb.dev; all four TLDs for daromadar, suraagh and zaamin. Caveat: an RDAP 404 plus empty DNS strongly suggests unregistered but is not a registrar availability check, and premium or reserved names can still be unavailable. silsila.io shows why DNS alone is unreliable: no NS answer, yet RDAP returned 200.

**Spec impact proposed:** If the spec names a project domain, use one that is actually open: qurb.dev or qurb.sh for the vector library, daromadar.dev for the app, munshi.sh as the only munshi option among the four TLDs.

Sources: dig +short NS <name>.<tld> (run locally for all 8 names x dev/io/sh/ai/com); https://pubapi.registry.google/rdap/domain/qurb.dev; https://rdap.org/domain/qurb.ai; https://rdap.identitydigital.services/rdap/domain/qurb.io; https://rdap.identitydigital.services/rdap/domain/silsila.io; https://rdap.identitydigital.services/rdap/domain/zaamin.ai

### Q11 — Homebrew formula or cask collisions for any of the 8 names.

- **Verdict:** confirmed (confidence high)

https://formulae.brew.sh/api/formula/<name>.json and https://formulae.brew.sh/api/cask/<name>.json returned HTTP 404 for all eight names. No formula or cask uses any of them.

Sources: https://formulae.brew.sh/api/formula/munshi.json; https://formulae.brew.sh/api/cask/munshi.json; https://formulae.brew.sh/api/formula/qurb.json; https://formulae.brew.sh/api/formula/tijori.json

### Q12 — Ergonomics: length, typing, pronunciation, misspelling risk and search uniqueness per name.

- **Verdict:** new_info (confidence medium)

Assessment built on the measured collision counts; pronunciation and misspelling judgments are my own reading, not measured. munshi (6): easy to type and say; low uniqueness (1321 GitHub hits, surname and title). daromadar (9): longest; repeated a/o vowels make daramadar / daromdar likely typos; fully unique (0 GitHub hits). nuqta (5): short; the q-without-u and the nukta variant cause misspelling; medium uniqueness (184 hits, a diacritic's name). qurb (4): shortest; q-u-r-b is unfamiliar to English readers and may be heard as "curb" or "kurb"; GitHub substring search is polluted by "qurban" (1617 hits) but only 3 exact-name repos. suraagh (7): double a plus gh is hard to spell from hearing; near unique (2 hits). zaamin (6): double a is the only trap; near unique in software (21 hits). silsila (7): easy and rhythmic; low uniqueness (632 hits, cultural term, silsilah variant). tijori (6): easy; low uniqueness in the vault category (131 hits, 60 exact).

**Spec impact proposed:** Add a short naming rationale per library that states the known typo variants and, for qurb, a pronunciation hint in the README.

Sources: https://api.github.com/search/repositories?q=munshi+in:name&sort=stars&order=desc&per_page=5; https://api.github.com/search/repositories?q=qurb+in:name&sort=stars&order=desc&per_page=100; https://api.github.com/search/repositories?q=tijori+in:name&sort=stars&order=desc&per_page=100

### Q13 — User request: install pdftoppm for future use.

- **Verdict:** unverifiable (confidence high)

Not carried out. This agent is restricted to read-only actions and the session is in plan mode, so no install was run. Read-only checks: `command -v pdftoppm` found nothing on PATH; `command -v brew` returned /usr/local/bin/brew. The Homebrew formula API shows poppler stable 26.11.0, "PDF rendering library (based on the xpdf-3.0 code base)", with pdftoppm in its executables list alongside pdftotext, pdfimages, pdftocairo and others.

**Spec impact proposed:** none (environment setup, not a spec change). The install still needs to be done by a session that is allowed to change the system: `brew install poppler`.

Sources: command -v pdftoppm (local); command -v brew (local); https://formulae.brew.sh/api/formula/poppler.json

## Recommendations from this track

- Vector library: prefer qurb over nuqta. It is shorter, the meaning fits, and more namespace is open (npm, PyPI, qurb.dev, qurb.sh). Do it with eyes open about QurbSpace: ship the library with no binary called `qurb`, and steer clear of the sub-crate names that project already uses in its workspace.
- Whichever names are chosen, publish placeholder crates for the name and its -core companion soon. All of them are free today, but QurbSpace could publish `qurb-*` crates at any time and crates.io is first come, first served.
- App name: decide between ergonomics and ownership. munshi is nicer to type (`munshi` / `munshid`) but cannot own npm, the GitHub handle or .dev/.io/.ai, and competes with several existing "Munshi" AI assistants. daromadar is free everywhere but long, and `daromadard` is clumsy; if chosen, consider a short binary alias.
- Rewrite the draft's blanket "clean on crates.io" line as a dated table per registry. It is accurate for crates.io and misleading for silsila (npm and PyPI taken), tijori (PyPI taken, fintech brand) and munshi (npm taken).
- For silsila and tijori, plan alternate package names now if JS or Python bindings are ever intended, since the exact names are gone on those registries.
- Run a trademark search (USPTO, EUIPO, Indian IP office) for munshi, tijori and qurb before any public launch; this check did not cover trademarks.
- pdftoppm still needs installing from a session with write permission: `brew install poppler` provides it.

## Open questions left by this track

- Trademarks were not checked for any name. No trademark database was queried, so registered marks for Munshi, Tijori (Tijori Finance) or Qurb in software classes remain unknown.
- Does QurbSpace intend to publish its `qurb-*` crates or a `qurb` binary package to crates.io or Homebrew? Its README only documents building from source; I found no statement either way.
- Domain availability is inferred from RDAP 404 plus empty DNS. Registrar-level availability and pricing (premium or reserved names) for qurb.dev, qurb.sh, daromadar.* and munshi.sh were not confirmed.
- Details of the GitHub accounts and of three repositories (QurbSpace, nuqta-ocr, munshi-ai/Munshi) come from search results and page fetches rather than the repo API, because the unauthenticated GitHub core rate limit (60/hour) was exhausted mid-run. Licence and creation dates for nuqta-ocr and munshi-ai/Munshi were not retrieved.
- The exact-name repo count for suraagh and daromadar was not run separately (their total counts were 2 and 0, so it would not change the picture).
- The pdftoppm install requested by the user is outstanding; it was outside what this read-only step could do.

## Gaps the skeptic found

- zaamin (the durable-execution library) is in the brief, but none of the six critical findings cover it. A live crates.io check shows zaamin and zaamin-core both return 404, so they are free on crates.io. GitHub, npm, PyPI and domains were not checked for zaamin by the findings or by me.
- The brief says the name 'suraagh' is a placeholder for the vector library. It is not covered by the critical findings, and I did not check it.
- The GitHub API rate-limited my unauthenticated calls, so I could not re-verify these GitHub numbers: repo counts and creation dates for the user accounts, search total_count and exact-name counts, and pushed dates. Handle existence was confirmed by an HTTP 200 or 404 on github.com/<name> instead. Only daromadar returned 404.
- qurb.dev and qurb.sh show no DNS, so a .dev or .sh domain may be available for qurb. nuqta.dev and nuqta.io are on Cloudflare. nuqta.ai appears to be on Afternic, which suggests it is for sale. Domain status was not a focus of the findings for qurb and nuqta.
- The findings do not say that the crates.io dependency names inside QurbSpace are workspace-local path dependencies. They are not published, so they are only a risk if QurbSpace publishes them later. All nine returned 404 today.
- Crates.io availability is a point-in-time check. crates.io also rejects names that normalise to an existing crate, so hyphen and underscore variants such as qurb_core and qurb-core are treated as the same name. The findings do not mention this normalisation.
