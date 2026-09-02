# Security Policy

## Supported versions

Wasabi is currently pre-1.0. Security fixes are applied to the latest public beta; older preview and beta builds may not receive backports.

## Reporting a vulnerability

Do not publish an issue containing account data, pairing material, message content, media keys, or an exploitable security report. Use the repository's [private security-advisory form](https://github.com/salman0ansari/wasabi/security/advisories/new). Include the affected version, platform, content-free reproduction steps, impact, and any proposed mitigation.

The advisory form is the public point of contact; reports and follow-up remain private to repository maintainers. Do not use the public issue tracker for suspected vulnerabilities. Wasabi remains an unofficial beta client, so use a dedicated test account when compromise or message loss would create unacceptable risk.

## Sensitive-data expectations

Normal logs and exported diagnostics must remain content-free and redact account identifiers. QR payloads, phone-number pairing codes, message bodies, phone numbers, media keys, and downloaded content must never enter normal logs.
