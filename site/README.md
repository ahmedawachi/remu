# The download page

What `https://remu.guardyn.dev` shows a browser. The same address is the public
relay: a WebSocket upgrade goes to `remu-relay`, anything else gets this page.

`index.html` is a template. The deploy fills in every `@NAME@` from the release
it publishes (version, date, each file's name, size and SHA-256), so the page
can only ever offer files that are really on the server. It keeps either the
`<!--RELEASE-->` or the `<!--NORELEASE-->` blocks, and the `<!--LINUX-->` ones
only when there is a Linux file, and refuses to publish a page with a
placeholder left in it.

Everything is served from the same origin under a strict Content-Security-Policy:
no inline script or style, no third-party fonts, images or analytics.
`assets/page.js` only reorders the two download buttons so the visitor's own
system comes first; without it both are shown, Mac first.
