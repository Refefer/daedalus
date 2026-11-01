# Security notes (7C Rust firmware)

What the device exposes, what it trusts, and what it deliberately leaves out.

## Listeners

| Listener | When | Protection |
|---|---|---|
| Wi-Fi setup hotspot: WPA2 access point, DNS on UDP 53, HTTP on 80 | Only while setup is open: first boot without Wi-Fi settings, or "Add a network" in Settings. Closes on success or after 10 minutes. | WPA2 with a random 9-character password shown only on the device's screen (physical presence). At most 2 stations and 3 HTTP sockets. |
| Web page: HTTPS on 443, HTTP on 80 (redirect only), mDNS | While Wi-Fi is connected and Settings → Web page is on (the default) | TLS with a self-signed certificate made on the device; every `/api/` route needs the access code as a bearer token |

Nothing else listens. There is no OTA (firmware is flashed over USB) and no inbound MCP or remote
control.

## Setup hotspot

Clients on the hotspot are untrusted. Their input is parsed by `voice_core::portal`, which is
host-tested with malformed input:

- DNS: only standard queries with one question are answered (every name resolves to the device,
  which is how phones discover the page). Names are length-checked, compression pointers in
  questions are rejected, messages over 512 bytes are dropped.
- HTTP: the connect form is read up to 1 KB (8 fields, percent-decoding to valid UTF-8); the SSID
  and password must pass the same validation as stored settings. One join attempt at a time.
  Request headers are capped at 1 KB by the server.
- The page only offers: the scan list, a join attempt, and its status. It can't read stored
  settings or passwords.

## Web page

The page lets anyone with the access code read and change every setting, start, download and
delete recordings, and ask the assistant questions (including about the notes and transcripts on
the card). Its protections:

- **Transport:** HTTPS. The device makes an ECDSA P-256 key and a self-signed certificate (CN and
  DNS name `w7c-xxxx.local`) the first time the page starts, with the radio on so the random
  numbers are hardware-random, and keeps them in NVS. Browsers warn once; Settings → Web page
  shows the start of the certificate's SHA-256 fingerprint to compare. Port 80 answers every
  request with a redirect to HTTPS and nothing else.
- **Access code:** 100 random bits (20 base32 characters), shown on the device (hidden until
  "Show access code" is tapped) and in a QR code that opens the page signed in (the code travels
  in the URL fragment, which browsers don't send to servers; the page moves it into its storage
  and removes it from the address bar). "New code" replaces it at once. Compared in constant
  time; a wrong code waits 1 s before its 401.
- **No cookies or ambient credentials:** the code goes in an `Authorization` header that only the
  page's own script sets, so another site can't make a browser act on the device (no CSRF).
- **What needs no code:** the page's static files (HTML, JS, CSS). Everything under `/api/` needs it.
- **Debugging routes:** with the code, `/api/log` reads the recent log (it includes what was
  said to the assistant), `/api/screen` a picture of the screen, and `/api/scene` and
  `/api/touch` show scenes and play taps and drags on the screen. They give no more than the
  code already does (settings, recordings, asking the assistant), but they make the device act
  on screen without anyone touching it.
- **Secrets stay masked:** settings go out with every password, key and token replaced by `****`;
  posting `****` back keeps the stored value. A new Wi-Fi network's password has to be typed.
  Providers' keys and extra header values are masked the same way and kept by provider name
  (a renamed provider needs its key typed again), since headers often carry a gateway's key;
  header names and values are checked so a header can't add another or end the request head,
  and the headers that frame a request can't be set.
- **Self-signed certificates:** only for a provider the owner marks "Accept a self-signed
  certificate". Trust on first use, then pinned: the device trusts the certificate the server
  presents when the provider is saved (or on its first request) and refuses any other, which
  waits on the settings page for the owner to accept (both SHA-256 fingerprints shown). Every
  other TLS connection, and any URL a model chooses (`web_fetch`, search), is checked against
  the certificate bundle; the build option that allows skipping verification
  (`CONFIG_ESP_TLS_SKIP_SERVER_CERT_VERIFY`) only takes effect for a connection made without a
  certificate source, which `agent/http.rs` does only for such a provider, then compares the
  fingerprint itself. The first sight is unverified: save the provider on a network you trust.
- **Input:** a settings document is at most 16 KB, parsed strictly (`Settings::from_json_strict`:
  the same validation as stored settings, unknown fields rejected) and applied whole or not at
  all. Saves from a stale copy are refused (409).
- **Downloads:** the page asks for a ticket (with the code), then fetches
  `/dl/<ticket>/<file>` as a plain link so the browser can show progress and resume. A ticket is
  128 random bits, names one recording, and expires after 10 minutes. File names come from a
  fixed list and recording ids allow only `0-9 A-Z a-z -`, so no path outside the recording's
  folder can be named.
- **Anyone with the code is the owner.** There are no user accounts or roles; the device trusts
  its LAN plus the code. Turn the page off in Settings → Web page if that's too much.

## Recordings

Recordings (audio, transcripts and notes) are kept unencrypted on the memory card:
anyone holding the card can read them. Recording shows a red chip in the top bar for as long as
it runs. The note taker writes down whatever the microphone hears, people in the room who
aren't part of the meeting included. Transcribing and note-taking send the audio and transcript
to the configured endpoint, like the assistant's own conversations. Delete recordings from the
web page when they're no longer needed.

Saved chats (Settings → Debugging, off by default) are kept unencrypted on the card too, in
`w7c/chats/`: what the assistant heard, the whole prompt (system prompt, recent conversation,
lists, notes or pages that were read), its replies and what every tool returned. Provider keys
and headers aren't in them (they're HTTP headers, not part of the request body). Turn it off
and delete them (Status tab) when done debugging.

Answers on the web page are rendered as text (lists and bold are built as elements; nothing the
model writes is inserted as HTML).

## OAuth sign-in

An MCP server can use OAuth instead of a fixed token. The owner registers the client with the
provider and signs in from the web page; the device does the exchange itself, with PKCE and a
random `state` checked against the address pasted back, so a stray address can't sign the device
in to someone else's account. Refresh and access tokens are stored in NVS apart from the settings
document, never shown on the page or written to the logs. A refused renewal forgets the tokens.

## Secrets at rest

Wi-Fi passwords, providers' API keys and extra headers, MCP tokens, the web page's private key and its access code are
stored in NVS without encryption. Anyone with
the device and a USB cable can read them. Flash encryption is a possible later hardening step;
it complicates USB reflashing. Secrets never appear in logs (`Debug` redacts them).

## Live programs

Live programs are code the model wrote, so "shown, not executed" no longer holds for them; what
holds instead is that they run sandboxed and can only do what was granted:

- QuickJS-ng with no file, network, timer or module access: the script reaches the device only
  through `__host()`, answered in Rust; 1 MB of memory, a stack limit, 500 ms of script time.
- `page()`/`json()` only for the program's listed hosts, under the same address floor as
  `web_fetch`.
- `tool()` only for tools the owner approved for the assistant and then allowed for this program
  in the test round, on screen. Unattended, a writing tool must also pass the purpose check
  (does this action fit what the program was approved for?), and a tool that may delete or
  overwrite never runs.
- `ask()` and `agent()` within an hourly budget; `agent()` only for unrestricted programs, with
  untrusted results screened and outgoing requests checked for private data read earlier in the
  run (in code first, then by the checker): a program that reads a calendar can't quietly send it
  to a host it may fetch.
- Approval is a tap on the device's screen; the buttons carry a random id the model can't know.

## Web pages the model asks for

`web_fetch` makes the device fetch a URL a model wrote, from inside the home network, so the
URL may come from a page the model read before (prompt injection) or be aimed at the network
itself (SSRF). `voice_core::url_guard` holds every such request to a floor no setting removes:
http and https only, no user names or passwords in URLs, no numeric-host tricks (`127.1`,
`0x7f.0.0.1`), and never loopback, link-local (including cloud metadata at `169.254.169.254`),
unspecified, multicast, broadcast, reserved or documentation ranges, or the device's own address.
Private networks (RFC 1918, carrier-grade NAT, IPv6 unique local) are refused unless the host is
listed under Settings → Web pages → LAN hosts; a block list removes hosts and their subdomains.
Addresses are judged as resolved (IPv4 carried in IPv6 judged as IPv4): a name that resolves to
any refused address is refused, and the socket connects to an address that was checked, with TLS
running over it, so a second DNS answer can't swap in another. Redirects (at most 3) are checked
the same way, and https never redirects to plain http. Bodies are streamed with byte, character
and time budgets. What the model reads is labelled as untrusted page content, and first a quick
check (`voice_core::checks::Check::Injection`, failing closed) asks whether it carries
instructions aimed at an assistant; such a page reaches the model only as a structured summary
(`voice_core::structured`: a fixed shape, validated, no tools, the page fenced as data), without
its links or the rest of its address. Checkers can be steered too, so this lowers the risk the
tools' limits leave; it doesn't replace them.

The endpoints the owner configured (the assistant, MCP servers) aren't held to this.

## Model and tool output

Text from the model and from MCP servers is shown, not executed. The agent's scenes are validated
against a fixed widget vocabulary with size caps (`voice_core::scene`). Widget actions call tools
the agent could call anyway.

MCP tools reach the model only once the owner approved them on the web page's Tools tab.
Approvals are stored apart from the settings document, so posting settings can't approve
anything, and approving every tool of a server needs the tool count the page showed. Each
approval holds a hash of the tool's name, description and input schema: a server that changes a
tool afterwards (a "rug pull") has it withheld until it is approved again. A tool that may delete
or overwrite (MCP's `destructiveHint`, true unless the server says otherwise) asks on the
device's screen every time: Approve / Cancel buttons carry a random id and are answered by the
UI directly, so a scene the model writes can't approve on the owner's behalf. Tool results are
screened for instructions aimed at the assistant, like web pages.
