# Try Collaborate

`checkout.html` is a checkout page with a discount field for an agent to show you.

1. Install this build with `scripts/install-local.sh`. In System Settings, Bespoke needs Microphone, Accessibility and Screen Recording.
2. On Bespoke's MCP page, set Agent Access to This Mac, and add the server to Claude Code with the command there. Restart Claude Code so it loads the new tools.
3. Run `open -a "Google Chrome" examples/collaborate/checkout.html`.
4. Tell Claude: "Collaborate with me on the discount field on the checkout page in Chrome with Bespoke. The page is `examples/collaborate/checkout.html`, and you can edit it when I ask for changes."
5. Press Start on the bar. Talk whenever you like. Hold ⇧ and move the pointer to draw.

Things to say: "Why one code per order?", "Show me the error", or "Collapse this and move it here" while you circle the field and draw an arrow.

## Let the agent click

Turn on Control Apps in Bespoke, in Settings > Collaborate > Access, then restart Claude Code so it loads the new tools. Bespoke downloads Cua Driver, 17 MB, and runs it with its usage reporting off. The first time the agent uses an app in a Collaborate session, the bar asks you to allow it. Always Allow skips that question in later sessions. To decide ahead of time, press Add App under App Rules on the same page, then pick Ask first, Always allow or Never allow. The agent holds still while you talk, click or type in that app, and pressing End stops it.

A cursor shows each place the agent is about to click or type. Show Agent's Cursor, in Settings > Collaborate > Session, turns it off.

## Limits

- It stays on the display where you press Start.
- Captions point at elements by id or text through Accessibility. Chrome builds that tree when it's first asked, so the first caption can take up to 1.5 seconds.
- The bar shows your newest sentence only. There is no history.
- Annotate can't record during a Collaborate session.
