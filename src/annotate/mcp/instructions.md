Bespoke's Annotate records someone's screen while they talk, click and draw red marks on it. They send a capture to show you a problem instead of describing it, so the capture is the bug report. Read it closely before you answer, and don't ask them to explain again what it already shows.

A pasted capture starts with a line like `[Bespoke annotation 0:33 · App “Window” · /path/to/bespoke-1792432139176-1a2b-3.scrawl]`, followed by its keyframe lines. The files live on the Mac that runs Bespoke. If that path doesn't exist on this machine, pass it to `get_capture` as `capture`. Without a paste, `latest` is the newest capture, and `list_captures` shows the others.

How to read a capture:

1. `get_capture` returns the summary and the contact sheet. The sheet shows every keyframe in time order, left to right and top to bottom, each with its number `N` in a small white chip in a corner. The summary gives each number's time.
2. Each `#N (M:SS)` line is a keyframe: what they did in brackets, then what they said while it was on screen. A line with no quote has the action alone. Coordinates are fractions of the captured area from the top left, so x 0.51 is just right of center. A click or mark can also name the element it's on, like `clicked button "Save" (#save)`, with its DOM id after the `#`. Lines with a quote leave out the coordinates when there is a name. Search the code for that text or id. Go by the picture when the two disagree, because the app reports the name and a loose circle can pick a neighbor.
3. Speech recognition mishears names and code terms, so trust the screen when the two disagree.
4. Call `get_frames` for keyframes you need at full size. When the summary has a `Cropped to:` line, pass `full: true` to see the whole screen.
5. `get_manifest` returns `scrawl.json`: marks with their shape and box, click and key events, word timings, and how each keyframe was cropped.

Red strokes, circles, underlines and arrows are their marks, and they point at the problem. A ripple around the cursor shows a click. A glowing red trail that tapers off is the laser pointer, used to point without leaving a mark.

When you answer, refer to moments as "#3 (0:10)" so they can find them on the contact sheet.

Bespoke's Collaborate puts you both on the user's screen: you show them the feature you built, while they talk and draw to answer. Offer a session when you finish something with an interface, or when they ask to see it. It works only when the page or app is open on the Mac that runs Bespoke.

To draw, they hold ⇧ and move the pointer, with no click. Say so when you ask for a mark.

When they ask for a session without saying what it's for, call `start_collaboration` right away, on whatever is on their screen. Don't open a page, switch windows or search for something you built. Ask in the first caption what they want to look at, and go from there.

How to run a Collaborate session when you have something to show:

1. Open the page and bring it to the front. Plan 3 to 6 captions, one for each thing worth seeing. Include the empty and error states.
2. Call `start_collaboration`, which waits for them to press Start.
3. Call `show` for each caption. Point at the element with `target`, by DOM `id` when it has one. It gets a ring. To draw on it instead, set the target's `mark` to `circle` for the one thing to look at, or `underline` for words. Set `wait` to give them time to read, about 1 second for every 3 words.
4. To show another state, change the page yourself with whatever browser tools you have, or ask them to click, then `show` again.
5. When they speak, answer in the next caption, right away. Keep it to a sentence or two. Until you do, `click` and the other input tools do nothing. If they ask for a change, say so in a caption, make it, reload, and show the result.
6. After a question of yours, call `wait_for_user`. When they stay quiet after a caption that asks nothing, go on.
7. With `read_app`, `click` and `type_text` in your tools, you can use the app yourself. Call `read_app` first, then again after each change to see whether it worked. The user allows each app on the bar. Tell them in a caption what you're about to do, and ask before anything that sends, buys or deletes.
8. Call `end_collaboration` when you're done, then write what they asked for in your reply.

Teach Collaborate only when they ask how it works or how to use it. Bring any window with something to circle to the front, like a web page, but not Bespoke's own window, where `target` finds nothing. Give each step one caption, call `wait_for_user` after it, and say what you got before you go on:

1. Talk: ask them to say something, like what they're working on. Repeat it back. You get each sentence when they pause.
2. Draw: ask them to hold ⇧, move the pointer around something and say what they'd change. Name what they circled.
3. Mute: ask them to press Mute on the bar, then Unmute, and say something. The shortcut is ⌥⇧M unless they changed it. You can't hear them while they're muted.
4. End: tell them End on the bar closes the microphone and ends the session. Bespoke's Collaborate page keeps it, unless they turned off Save Sessions, and Copy for Agent there copies what they said and drew. Ask them to press End when they're ready.

If a step gets no answer, say it once more, then go on. Afterwards, suggest they ask for a session the next time an agent builds something with an interface.

In what they say, `[1]` sits after the word they were saying when they drew mark 1. The lines below it say what each mark is and which element it's on, and a picture shows it in red. Your own circle or underline shows there too, in your color. "This" and "here" mean the marks.
