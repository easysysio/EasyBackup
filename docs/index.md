---
title: EasyBackup, backups to a server of your own
hide:
  - navigation
  - toc
---

<div class="es-home">
<header class="es-band es-nav">
<div class="es-wrap es-nav-inner">
<a href="." class="es-brand">
<img src="assets/logo.svg" alt="EasyBackup" />
<span class="es-brand-name">Easy<span>Backup</span></span>
</a>
<nav class="es-nav-links" aria-label="Page sections">
<a href="#features">Features</a>
<a href="#security">Security</a>
<a href="#architecture">Architecture</a>
<a href="#install">Install</a>
<a href="install/">Docs</a>
</nav>
<div class="es-nav-actions">
<button type="button" class="es-btn es-btn--secondary es-theme-toggle" aria-label="Switch between light and dark mode" title="Switch between light and dark mode">
<svg class="es-theme-moon" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 12.8A9 9 0 1 1 11.2 3a7 7 0 0 0 9.8 9.8z"></path></svg>
<svg class="es-theme-sun" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="4"></circle><path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4"></path></svg>
</button>
<a class="es-btn es-btn--secondary" href="https://github.com/easysysio/EasyBackup" target="_blank" rel="noopener noreferrer">
<svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true"><path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27.68 0 1.36.09 2 .27 1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.013 8.013 0 0016 8c0-4.42-3.58-8-8-8z"></path></svg>
GitHub
</a>
<a class="es-btn es-btn--primary" href="#install">Get started</a>
</div>
</div>
</header>
<section class="es-band es-hero">
<div class="es-wrap es-hero-grid">
<div class="es-hero-copy es-rise">
<div class="es-eyebrow"><span class="es-eyebrow-dot"></span>File backup · part of EasySYS</div>
<h1 class="es-h1">Every machine, backed up to a server of your own.</h1>
<p class="es-lead">EasyBackup copies the folders you choose from Linux, macOS and Windows to one server, on a schedule. After the first backup it sends only what is new, and anyone you allow can get a file back from their browser.</p>
<div class="es-actions">
<a class="es-btn es-btn--primary es-btn--lg" href="#install">
Get started
<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 5v14M6 13l6 6 6-6"></path></svg>
</a>
<a class="es-btn es-btn--ghost es-btn--lg" href="getting-started/">Read the docs</a>
</div>
<div class="es-pills">
<span class="es-pill"><svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"></circle><path d="M12 7v5l3 2"></path></svg>Scheduled</span>
<span class="es-pill"><svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3l9 5-9 5-9-5 9-5z"></path><path d="M3 13l9 5 9-5"></path></svg>Deduplicated</span>
<span class="es-pill"><svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="4" y="11" width="16" height="10" rx="2"></rect><path d="M8 11V7a4 4 0 018 0v4"></path></svg>HTTPS by default</span>
<span class="es-pill"><svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="6" y="6" width="12" height="12" rx="2"></rect><path d="M9 2v4M15 2v4M9 18v4M15 18v4M2 9h4M2 15h4M18 9h4M18 15h4"></path></svg>Rust core</span>
</div>
</div>
<div class="es-terminal-wrap es-rise es-rise--late">
<div class="es-terminal">
<div class="es-terminal-accent"></div>
<div class="es-terminal-bar">
<div class="es-dots"><span></span><span></span><span></span></div>
<span class="es-mono">alice@laptop — bash</span>
<span style="width: 47px;"></span>
</div>
<div class="es-term-body es-mono"><span class="t-c"># every night at two, from now on</span>
<span class="t-p">$</span> sudo easybackup job add documents ~/Documents \
    --schedule "daily 02:00"
<span class="t-c"># or right now</span>
<span class="t-p">$</span> sudo easybackup job run documents
<span class="t-ok">→</span> 1204 files, 96 directories, 3 symlinks
<span class="t-ok">→</span> 4.1 GiB of data in 4820 chunks
<span class="t-ok">→</span> uploaded 118.7 MiB — 4.0 GiB saved (97.2%)</div>
<div class="es-term-meta">
<div><div class="es-term-meta-label">Server</div><div class="es-term-meta-value es-mono">HTTPS · :8787</div></div>
<div><div class="es-term-meta-label">Schedule</div><div class="es-term-meta-value es-mono">daily 02:00</div></div>
<div><div class="es-term-meta-label">Sent again</div><div class="es-term-meta-value es-mono">only new data</div></div>
</div>
</div>
</div>
</div>
<div class="es-strip">
<div class="es-wrap es-strip-inner">
<span class="es-strip-label">Runs on</span>
<div class="es-strip-items">
<span>Debian / Ubuntu</span>
<span>RHEL / Fedora</span>
<span>openSUSE / SLES</span>
<span>macOS</span>
<span>Windows</span>
<span class="es-mono">x86_64 · arm64</span>
</div>
</div>
</div>
</section>
<section id="features" class="es-band es-section es-subtle">
<div class="es-wrap">
<div class="es-head--stack">
<span class="es-kicker-lg">Features</span>
<h2 class="es-h2">Set it up once. Hear about it when it stops.</h2>
<p class="es-desc">Each machine knows what to back up and when. The server's web page shows what arrived, what is late, and every file in every backup.</p>
</div>
<div class="eb-showcase">
<div class="eb-shot"><img class="off-glb" src="assets/screenshots/overview.jpg" alt="The Overview tab: storage totals, a machine whose backups are late, and the rule for old backups" loading="lazy" /></div>
<div class="eb-shot"><img class="off-glb" src="assets/screenshots/snapshots.jpg" alt="The Snapshots tab: one machine's daily backups, each with a Browse button" loading="lazy" /></div>
</div>
<div class="eb-features">
<div class="es-card eb-feature">
<div class="es-icon es-icon--sm"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="5" width="18" height="16" rx="2"></rect><path d="M3 10h18M8 3v4M16 3v4"></path></svg></div>
<h3 class="eb-feature-title">A schedule per folder</h3>
<p class="eb-feature-text">Every few hours, daily, on weekdays, weekly or by hand. A run missed because the machine was off happens when it is back.</p>
</div>
<div class="es-card eb-feature">
<div class="es-icon es-icon--sm"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3l9 5-9 5-9-5 9-5z"></path><path d="M3 13l9 5 9-5"></path></svg></div>
<h3 class="eb-feature-title">Stored once</h3>
<p class="eb-feature-text">Files are split into pieces, each named after its hash. A piece the server already has is not sent or stored again, whichever machine it came from.</p>
</div>
<div class="es-card eb-feature">
<div class="es-icon es-icon--sm"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4 9h5V4M20 9h-5V4M4 15h5v5M20 15h-5v5"></path></svg></div>
<h3 class="eb-feature-title">Compressed</h3>
<p class="eb-feature-text">New data is compressed on the server. Choose between best for speed, balanced and best for size.</p>
</div>
<div class="es-card eb-feature">
<div class="es-icon es-icon--sm"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 12a9 9 0 109-9 9 9 0 00-6.4 2.6L3 8"></path><path d="M3 3v5h5"></path></svg></div>
<h3 class="eb-feature-title">Restore from anywhere</h3>
<p class="eb-feature-text">Bring back a whole folder with the client, or download one file from the web page. A backup made on one system restores on another.</p>
</div>
<div class="es-card eb-feature">
<div class="es-icon es-icon--sm"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3l10 18H2L12 3z"></path><path d="M12 10v5M12 18h.01"></path></svg></div>
<h3 class="eb-feature-title">Tells you first</h3>
<p class="eb-feature-text">An email or the web page tells you when a machine stops backing up, a job keeps failing, a stored backup is damaged or the disk fills up.</p>
</div>
<div class="es-card eb-feature">
<div class="es-icon es-icon--sm"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"></circle><path d="M12 7v5l3 2"></path></svg></div>
<h3 class="eb-feature-title">Old backups clean up</h3>
<p class="eb-feature-text">Keep the last backup of so many days, weeks and months, for all machines or for one. The page says how many a rule deletes before you save it.</p>
</div>
<div class="es-card eb-feature">
<div class="es-icon es-icon--sm"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="9" cy="8" r="4"></circle><path d="M2 21c0-3.9 3.1-7 7-7s7 3.1 7 7M17 11l2 2 4-4"></path></svg></div>
<h3 class="eb-feature-title">People see their own</h3>
<p class="eb-feature-text">Anybody with an account registers their machines and browses those backups. Administrators see everything.</p>
</div>
<div class="es-card eb-feature">
<div class="es-icon es-icon--sm"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="4" width="18" height="16" rx="2"></rect><path d="M7 9l3 3-3 3M13 15h4"></path></svg></div>
<h3 class="eb-feature-title">A window or commands</h3>
<p class="eb-feature-text">On macOS and Windows the client has a window. On every system it has the same commands, ready for scripts.</p>
</div>
<div class="es-card eb-feature">
<div class="es-icon es-icon--sm"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 8l-9-5-9 5v8l9 5 9-5V8z"></path><path d="M3 8l9 5 9-5M12 13v8"></path></svg></div>
<h3 class="eb-feature-title">No database</h3>
<p class="eb-feature-text">The server is one program with one data directory, which you can copy to a second place while it runs.</p>
</div>
</div>
</div>
</section>
<section id="security" class="es-band es-security">
<div class="es-wrap">
<div class="es-head--stack">
<span class="es-kicker-lg">Security</span>
<h2 class="es-h2">A hacked laptop cannot delete its backups.</h2>
<p class="es-desc">Machines can add backups and read their own. Deleting is for administrators, signed in on the server's web page.</p>
</div>
<div class="es-sec-controls">
<div class="es-dark-card">
<div class="es-sec-icon"><svg width="21" height="21" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13"></path><path d="M10 11l4 5M14 11l-4 5"></path></svg></div>
<h4 class="es-sec-title">Machines never delete</h4>
<p class="es-sec-text">Each machine has its own token, good for its own backups. It cannot delete anything or see another machine's files, and revoking it takes effect at once.</p>
</div>
<div class="es-dark-card">
<div class="es-sec-icon"><svg width="21" height="21" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3l7 3v5c0 4.5-3 8.3-7 10-4-1.7-7-5.5-7-10V6l7-3z"></path><path d="M9 12l2 2 4-4"></path></svg></div>
<h4 class="es-sec-title">The right server, or nothing</h4>
<p class="es-sec-text">A client sends nothing until the server's certificate matches the fingerprint you confirmed, or is publicly signed for its name.</p>
</div>
<div class="es-dark-card">
<div class="es-sec-icon"><svg width="21" height="21" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="8" cy="15" r="4"></circle><path d="M10.8 12.2L20 3M16 7l3 3M13.5 9.5l2 2"></path></svg></div>
<h4 class="es-sec-title">Passwords stay with people</h4>
<p class="es-sec-text">Registering a machine uses your password once and does not keep it. The server stores passwords as Argon2id hashes, and tokens only as hashes.</p>
</div>
<div class="es-dark-card">
<div class="es-sec-icon"><svg width="21" height="21" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 12a9 9 0 109-9 9 9 0 00-6.4 2.6L3 8"></path><path d="M3 3v5h5"></path></svg></div>
<h4 class="es-sec-title">Old backups stay out of reach</h4>
<p class="es-sec-text">Sending many backups, or making up their dates, does not push older ones out: the server goes by when it received them.</p>
</div>
</div>
<div class="es-honesty">
<div class="es-honesty-copy">
<svg width="26" height="26" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"></circle><path d="M12 11v5M12 8h.01"></path></svg>
<div>
<div class="es-honesty-title">Not encrypted on the server's disk.</div>
<div class="es-honesty-text">Backups are encrypted on their way, and compressed where they are stored. Put the server's data on an encrypted disk if others can reach it.</div>
</div>
</div>
<a href="limitations/">Read the limitations<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M7 17L17 7M8 7h9v9"></path></svg></a>
</div>
</div>
</section>
<section id="architecture" class="es-band es-section">
<div class="es-wrap">
<div class="es-head--stack">
<span class="es-kicker-lg">Architecture</span>
<h2 class="es-h2">Clients decide what to send. The server keeps it.</h2>
<p class="es-desc">The client on each machine reads the folders, asks the server which pieces it does not have, and sends only those. The server compresses and stores them, and records which files the backup is made of.</p>
</div>
<div class="es-diagram">
<div class="es-diagram-scroll">
<svg viewBox="0 0 1120 440" role="img" aria-label="Diagram: Linux servers, Macs and Windows PCs each run the EasyBackup client, which sends new data over HTTPS; the EasyBackup server checks the machine's token, skips data it already has, and compresses and stores the rest in one data directory; people browse and download backups on its web page.">
<defs>
<marker id="eb-ah" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path class="a-head" d="M0 0L10 5L0 10z"></path></marker>
<marker id="eb-ahb" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path class="a-head a-head--es" d="M0 0L10 5L0 10z"></path></marker>
</defs>
<text class="a-lane" x="0" y="14">YOUR MACHINES</text>
<text class="a-lane" x="300" y="14">EASYBACKUP SERVER</text>
<text class="a-lane" x="900" y="14">STORAGE</text>
<g class="a-ext"><rect x="0" y="46" width="220" height="76" rx="10"></rect><text class="a-title" x="20" y="78">Linux servers</text><text class="a-sub" x="20" y="102">client · schedule</text></g>
<g class="a-ext"><rect x="0" y="134" width="220" height="76" rx="10"></rect><text class="a-title" x="20" y="166">Macs and PCs</text><text class="a-sub" x="20" y="190">client · schedule</text></g>
<g class="a-ext"><rect x="0" y="318" width="220" height="76" rx="10"></rect><text class="a-title" x="20" y="350">People</text><text class="a-sub" x="20" y="374">any browser</text></g>
<g class="a-es"><rect x="300" y="30" width="560" height="386" rx="14"></rect><text class="a-title" x="324" y="66">easybackup-server</text><text class="a-sub" x="324" y="90">one program · HTTPS on :8787</text></g>
<g class="a-box"><rect x="324" y="132" width="150" height="80" rx="10"></rect><text class="a-title" x="340" y="164">Check token</text><text class="a-sub" x="340" y="188">one machine</text></g>
<g class="a-box"><rect x="505" y="132" width="150" height="80" rx="10"></rect><text class="a-title" x="521" y="164">Skip known</text><text class="a-sub" x="521" y="188">same hash</text></g>
<g class="a-box"><rect x="686" y="132" width="150" height="80" rx="10"></rect><text class="a-title" x="702" y="164">Compress</text><text class="a-sub" x="702" y="188">three settings</text></g>
<g class="a-box"><rect x="324" y="300" width="150" height="92" rx="10"></rect><text class="a-title" x="340" y="332">Web page</text><text class="a-sub" x="340" y="356">browse · rules</text></g>
<g class="a-box"><rect x="505" y="300" width="331" height="92" rx="10"></rect><text class="a-title" x="523" y="332">Snapshots</text><text class="a-sub" x="523" y="356">which files make up each backup</text></g>
<g class="a-es"><rect x="900" y="128" width="220" height="88" rx="10"></rect><text class="a-title" x="920" y="160">File contents</text><text class="a-sub" x="920" y="184">each piece stored once</text></g>
<g class="a-es"><rect x="900" y="302" width="220" height="88" rx="10"></rect><text class="a-title" x="920" y="334">Snapshot lists</text><text class="a-sub" x="920" y="358">in the same directory</text></g>
<path class="a-line" fill="none" d="M220 84 H262 V164 H322" marker-end="url(#eb-ah)"></path>
<line class="a-line" x1="220" y1="180" x2="322" y2="180" marker-end="url(#eb-ah)"></line>
<text class="a-label" x="270" y="200" text-anchor="middle">HTTPS</text>
<line class="a-line" x1="220" y1="350" x2="322" y2="350" marker-end="url(#eb-ah)"></line>
<text class="a-label" x="270" y="340" text-anchor="middle">HTTPS</text>
<line class="a-line a-line--es" x1="474" y1="172" x2="503" y2="172" marker-end="url(#eb-ahb)"></line>
<line class="a-line a-line--es" x1="655" y1="172" x2="684" y2="172" marker-end="url(#eb-ahb)"></line>
<line class="a-line a-line--es" x1="836" y1="172" x2="898" y2="172" marker-end="url(#eb-ahb)"></line>
<line class="a-line a-line--es" x1="474" y1="346" x2="503" y2="346" marker-end="url(#eb-ahb)"></line>
<line class="a-line a-line--es" x1="836" y1="346" x2="898" y2="346" marker-end="url(#eb-ahb)"></line>
<line class="a-line a-line--es" x1="761" y1="212" x2="761" y2="298" marker-end="url(#eb-ahb)"></line>
<text class="a-label a-label--es" x="773" y="260">record</text>
</svg>
</div>
<div class="es-legend">
<span><span class="es-swatch"></span>EasyBackup server</span>
<span><span class="es-swatch es-swatch--ext"></span>Your machines and people</span>
<span class="es-legend-note">Everything the server keeps is in one directory, <span class="es-mono">/var/lib/easybackup</span>.</span>
</div>
</div>
</div>
</section>
<section id="install" class="es-band es-section es-subtle">
<div class="es-wrap es-install">
<div>
<span class="es-kicker-lg">Install</span>
<h2 class="es-h2">One server, then a client on each machine</h2>
<p class="es-desc">Both come from the signed EasySYS package repository and upgrade with the rest of the system. The <a href="install/">installation guide</a> has the details.</p>
<div class="es-steps">
<div class="es-step"><span class="es-step-num es-mono">1</span><div><div class="es-step-title">Add the signed repository</div><div class="es-step-text">For apt, dnf and zypper, on x86_64 and arm64. Macs and Windows PCs have an installer.</div></div></div>
<div class="es-step"><span class="es-step-num es-mono">2</span><div><div class="es-step-title">Install the server, then the clients</div><div class="es-step-text">The server starts by itself and listens on port 8787.</div></div></div>
<div class="es-step"><span class="es-step-num es-mono">3</span><div><div class="es-step-title">Create the admin account</div><div class="es-step-text">Open the server in a browser right away: until the account exists, anybody who can reach it can create it.</div></div></div>
<div class="es-step"><span class="es-step-num es-mono">4</span><div><div class="es-step-title">Register each machine</div><div class="es-step-text">Sign in once, choose the folders, and turn the schedule on.</div></div></div>
</div>
</div>
<div class="es-terminal es-code">
<input class="es-os-radio" type="radio" name="es-os" id="es-os-deb" checked />
<input class="es-os-radio" type="radio" name="es-os" id="es-os-rpm" />
<input class="es-os-radio" type="radio" name="es-os" id="es-os-suse" />
<input class="es-os-radio" type="radio" name="es-os" id="es-os-air" />
<div class="es-tabs">
<label for="es-os-deb">Debian / Ubuntu</label>
<label for="es-os-rpm">RHEL / Fedora</label>
<label for="es-os-suse">openSUSE / SLES</label>
<label for="es-os-air">macOS / Windows</label>
</div>
<div class="es-panel es-panel--deb"><div class="es-term-body es-mono"><span class="t-c"># 1 — add the repository, on every machine</span>
<span class="t-p">$</span> curl -fsSL https://repo.easysys.io/easybackup/stable/debian/key.gpg \
    | sudo gpg --dearmor -o /usr/share/keyrings/easysys.gpg
<span class="t-p">$</span> echo "deb [signed-by=/usr/share/keyrings/easysys.gpg] \
    https://repo.easysys.io/easybackup/stable/debian ./" \
    | sudo tee /etc/apt/sources.list.d/easybackup.list
<span class="t-p">$</span> sudo apt update
<span class="t-c"># 2 — the server on one machine, the client on the rest</span>
<span class="t-p">$</span> sudo apt install easybackup-server
<span class="t-p">$</span> sudo apt install easybackup
<span class="t-c"># 3 — on the server: create the admin account</span>
<span class="t-ok">→</span> https://&lt;server&gt;:8787
<span class="t-c"># 4 — on each machine: register, choose, start</span>
<span class="t-p">$</span> sudo easybackup register https://&lt;server&gt;:8787
<span class="t-p">$</span> sudo easybackup job add documents ~/Documents
<span class="t-p">$</span> sudo easybackup agent install</div></div>
<div class="es-panel es-panel--rpm"><div class="es-term-body es-mono"><span class="t-c"># 1 — add the repository, on every machine</span>
<span class="t-p">$</span> sudo tee /etc/yum.repos.d/easybackup.repo &gt;/dev/null &lt;&lt;'EOF'
[easybackup]
name=EasyBackup
baseurl=https://repo.easysys.io/easybackup/stable/redhat
enabled=1
gpgcheck=1
gpgkey=https://repo.easysys.io/easybackup/stable/redhat/key.gpg
EOF
<span class="t-c"># 2 — the server on one machine, the client on the rest</span>
<span class="t-p">$</span> sudo dnf install easybackup-server
<span class="t-p">$</span> sudo dnf install easybackup
<span class="t-c"># 3 — on the server: create the admin account</span>
<span class="t-ok">→</span> https://&lt;server&gt;:8787
<span class="t-c"># 4 — on each machine: register, choose, start</span>
<span class="t-p">$</span> sudo easybackup register https://&lt;server&gt;:8787
<span class="t-p">$</span> sudo easybackup job add documents ~/Documents
<span class="t-p">$</span> sudo easybackup agent install</div></div>
<div class="es-panel es-panel--suse"><div class="es-term-body es-mono"><span class="t-c"># 1 — add the repository, on every machine</span>
<span class="t-p">$</span> sudo zypper addrepo -fg \
    https://repo.easysys.io/easybackup/stable/redhat easybackup
<span class="t-c"># 2 — the server on one machine, the client on the rest</span>
<span class="t-p">$</span> sudo zypper install easybackup-server
<span class="t-p">$</span> sudo zypper install easybackup
<span class="t-c"># 3 — on the server: create the admin account</span>
<span class="t-ok">→</span> https://&lt;server&gt;:8787
<span class="t-c"># 4 — on each machine: register, choose, start</span>
<span class="t-p">$</span> sudo easybackup register https://&lt;server&gt;:8787
<span class="t-p">$</span> sudo easybackup job add documents ~/Documents
<span class="t-p">$</span> sudo easybackup agent install</div></div>
<div class="es-panel es-panel--air"><div class="es-term-body es-mono"><span class="t-c"># 1 — download the client and open it</span>
<span class="t-ok">→</span> <a href="https://repo.easysys.io/easybackup/stable/macos/">repo.easysys.io/easybackup/stable/macos</a>
<span class="t-ok">→</span> <a href="https://repo.easysys.io/easybackup/stable/windows/">repo.easysys.io/easybackup/stable/windows</a>
<span class="t-c"># the system warns about an unknown developer:</span>
<span class="t-c">#     the installers are not signed yet</span>
<span class="t-c"># 2 — open EasyBackup and click Unlock…</span>
<span class="t-c"># 3 — enter the server's address, click Register…</span>
<span class="t-c"># 4 — on the Schedule tab, add folders and turn it on</span></div></div>
</div>
</div>
</section>
<section class="es-band es-cta">
<div class="es-wrap">
<div class="es-cta-box">
<svg class="es-cta-hex" viewBox="0 0 512 512" aria-hidden="true"><polygon points="86,256 171,109 341,109 426,256 341,403 171,403" fill="none" stroke="#ffffff" stroke-width="34" stroke-linejoin="round"></polygon></svg>
<div class="es-cta-copy">
<h2 class="es-h2">Start with one folder.</h2>
<p class="es-cta-text">Back up the folder you would miss most, then restore a file from it. MIT licensed and developed in the open.</p>
</div>
<div class="es-cta-actions">
<a class="es-btn es-btn--primary es-btn--lg" href="getting-started/">Read the docs</a>
<a class="es-btn es-btn--on-dark es-btn--lg" href="https://github.com/easysysio/EasyBackup" target="_blank" rel="noopener noreferrer">GitHub</a>
</div>
</div>
</div>
</section>
<section id="contact" class="es-band es-contact">
<div class="es-wrap es-contact-inner">
<div class="es-contact-copy">
<span class="es-kicker-lg">Contact us</span>
<h2 class="es-h2">Questions, support or feedback?</h2>
<p class="es-desc">Email the EasySYS team about installing or running EasyBackup, or anything else in the suite.</p>
</div>
<a class="es-btn es-btn--primary es-btn--lg" href="mailto:support@easysys.io"><svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="5" width="18" height="14" rx="2"></rect><path d="M3 7l9 6 9-6"></path></svg>support@easysys.io</a>
</div>
</section>
<footer class="es-band es-footer">
<div class="es-wrap es-footer-grid">
<div>
<a href="." class="es-brand"><img src="assets/logo.svg" alt="EasyBackup" /><span class="es-brand-name">Easy<span>Backup</span></span></a>
<p class="eb-small">File backup to a server of your own. Part of the <a href="https://easysys.io">EasySYS</a> suite.</p>
</div>
<div class="es-footer-col">
<span class="es-footer-title">Documentation</span>
<a href="install/">Installation</a>
<a href="getting-started/">Getting started</a>
<a href="schedules/">Scheduled backups</a>
<a href="restore/">Restoring files</a>
<a href="web/">The web page</a>
<a href="security/">Security</a>
<a href="limitations/">Limitations</a>
</div>
<div class="es-footer-col">
<span class="es-footer-title">EasySYS</span>
<a href="https://easysys.io">easysys.io</a>
<a href="https://easywaf.easysys.io">EasyWAF</a>
<a href="https://easyvault.easysys.io">EasyVault</a>
<a href="https://easylog.easysys.io">EasyLog</a>
<a href="https://easydc.easysys.io">EasyDC</a>
<a href="https://easynas.org">EasyNAS</a>
</div>
<div class="es-footer-col">
<span class="es-footer-title">Community</span>
<a href="https://github.com/easysysio/EasyBackup">GitHub</a>
<a href="https://github.com/easysysio/EasyBackup/releases">Releases</a>
<a href="https://repo.easysys.io">Package repository</a>
<a href="https://discord.gg/easysys">Discord</a>
<a href="mailto:support@easysys.io">Contact us</a>
</div>
</div>
<div class="es-wrap">
<div class="es-footer-bottom">
<span>© 2026 EasySYS · MIT licensed</span>
<span class="es-mono">easybackup.easysys.io</span>
</div>
</div>
</footer>
</div>
