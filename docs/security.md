# Security notes (7C Rust firmware)

What the device exposes, what it trusts, and what it deliberately leaves out.

## Listeners

| Listener | When | Protection |
|---|---|---|
| Wi-Fi setup hotspot: WPA2 access point, DNS on UDP 53, HTTP on 80 | Only while setup is open: first boot without Wi-Fi settings, or "Add a network" in Settings. Closes on success or after 10 minutes. | WPA2 with a random 9-character password shown only on the device's screen (physical presence). At most 2 stations and 3 HTTP sockets. |
| LAN settings page (M4) | Only while a pairing window is open | 6-digit on-screen code in a header (no cookies, so no CSRF), 5 tries |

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

## Secrets at rest

Wi-Fi passwords, the API key and MCP tokens are stored in NVS without encryption. Anyone with
the device and a USB cable can read them. Flash encryption is a possible later hardening step;
it complicates USB reflashing. Secrets never appear in logs (`Debug` redacts them).

## Model and tool output

Text from the model and from MCP servers is shown, not executed. The agent's scenes are validated
against a fixed widget vocabulary with size caps (`voice_core::scene`). Widget actions call tools
the agent could call anyway; tools an MCP server marks destructive will ask for an on-screen
confirmation (M3).
