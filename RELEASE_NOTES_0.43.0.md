# Celeste 0.43.0

A reliability release. It fixes the most serious problem found in
testing: on Windows, a Celeste window left open for a day or two could
grow to several gigabytes of memory and start lagging, with hovers and
clicks landing a second or two late. Most of the rest is about the
moderation side holding up in a large group: events that could be lost on
the way to Discord, the log listener falling behind in a full instance,
and memory that grew for the length of a session. It also fixes
moderation pings, which had never worked.

**Coming from 0.41.0?** There was no public 0.42.0. It went out to testers
only, so everything it changed is listed here as well.

Updating is safe in both directions: this version adds a few fields to
its data files that older builds ignore, so going back to 0.41.0 loses
nothing.

## The window that grew and lagged on Windows

The growth was not Celeste's own data. A memory map of an affected window
showed about 4 GB of graphics upload memory: the same set of drawing
buffers made around seventy times over, where a healthy window has one. A
window in that state kept building its frames normally, so Celeste looked
fine from inside, but the frames were mostly never shown, and every one
of them left its buffers behind.

That matches two bugs in egui-wgpu, the part of the interface library
that draws through the graphics card, both fixed in newer releases:

- **A window could get stuck skipping frames.** After the display told it
  its drawing surface was out of date (a display changing mode, a game
  going in or out of fullscreen), the window could keep skipping frames
  with nothing to bring it back short of a resize. Fixed in egui-wgpu
  0.34.3.
- **Memory leaked while minimised.** Each skipped frame's buffers were
  only released once a frame was actually shown, so a minimised window
  piled them up. Fixed in egui-wgpu 0.34.0.

Celeste now uses eframe and egui 0.38 with wgpu 30. The same family of
problem was seen once before, in October, on a different graphics card, so
this is not specific to one card or driver.

## Minimised means idle

Celeste no longer draws anything while it is minimised. Everything that
does not need the window carries on as before: the VRChat log, text to
speech, Discord, the audit poll, a restart asked for from Discord or the
console, the two-factor prompt and the update check. Closing Celeste from
the taskbar while it is minimised still asks first, with the chime and the
spoken question, and the prompt is waiting when the window comes back. The
window catches up as soon as it is restored.

## Diagnostics

Help → Diagnostics has two new sections, so a report from a misbehaving
window says what is going on rather than only that something is:

- **Graphics:** the renderer setting, what is actually in use (DirectX 12,
  Vulkan or OpenGL), the graphics card and the driver.
- **Performance:** how long Celeste has been running, how long frames take
  to build, the time between frames while the mouse moves, the instance
  table's row count, console lines, the font texture, and Celeste's memory
  use.

If a window ever starts lagging again, a Diagnostics report from it, next
to one from a fresh window, is the most useful thing to send.

## File pickers and message boxes

The library behind Celeste's file pickers and message boxes (the Scarlet
import and the group import, among others) is updated. On Linux it fixes
file pickers on Wayland, picker windows that started in the wrong folder
or mangled file names with unusual characters when the zenity fallback was
in use, and a few memory leaks in the GTK dialogs.

## Alert sounds follow the volume slider on Windows

The text-to-speech volume slider turned the spoken announcements down on
Windows, but not the sounds before them: the nuisance siren, the
mixed-letter-name alert and the attention chime always played at full
volume. They now play at the slider's level, as they already did on Linux.

## Long sessions in one instance

- **The instance table draws only the rows on screen.** Everyone who left
  stays listed for the whole instance, and the table used to lay all of
  them out on every frame, so a long session in a busy instance made the
  whole window slower.
- **Checking names for characters the fonts cannot draw** used to go
  through the whole table on every frame, on every tab. It now happens
  only when the table changes.

## Licence agreement on first start

Celeste is licensed under the PolyForm Shield License 1.0.0, and that licence
only applies to people who agree to it. Until now nothing in the app said so.
Celeste now asks once, before anything else runs, with a short plain summary
of the terms and a link to the full licence (a copy is also saved in the data
folder as `LICENSE.txt`). "I don't agree" closes Celeste.

Everyone sees this once, including existing users. Updating Celeste does not
ask again; only a change to the licence itself does. Without a screen, start
Celeste with `--accept-license` or set `CELESTE_ACCEPT_LICENSE=1`. On Linux
the dialog uses zenity, or kdialog where zenity is not installed, drawn
wide enough to read; with neither, use the same flag.

The same screen explains the antivirus warning below.

## About the ClamAV warning

ClamAV, one of the engines on VirusTotal, flags Celeste's Windows builds as
`Win.Trojan.ChaosBotDLL`. This is a false detection, and it has been reported
to ClamAV. Celeste is a Rust program with a built-in Discord bot that uses
Windows' speech engine through PowerShell, which is the same broad shape as
that malware family. Every other engine reports the build as clean, and the
source and the GitHub Actions build that produced it are public.

## Moderation pings now work

The "Discord: Ping on Instance Warn / Instance Kick / Member Remove / User
Ban / User Unban" settings were carried over from Scarlet, but nothing read
them, so changing one did nothing. The first message in a moderation thread
also never said who acted.

That first message now starts with the moderator, as Scarlet's did:

- a ping, when the setting for that event type is on;
- their name, when it is off;
- "Unknown Discord id for actor … (Use `/staff-list add` …)", when their
  Discord account is not linked to their VRChat account. Without a link
  there is nobody to ping, so this is also the quickest way to see who
  still needs linking.

## The bot-indicator call-out now fires

The `hexed.cc` call-out added in 0.41.0 never matched anyone. VRChat does
not return a bio as it was typed: it swaps most punctuation for lookalike
characters, so `hexed.cc` arrives as `hexed․cc` with a "one dot leader"
in place of the full stop. Celeste now turns those back into ordinary
characters before comparing, along with full-width letters and invisible
characters, so the entries in `bot_bio_markers.json` match bios as VRChat
actually sends them.

## A call-out for accounts that are in and out within a second

Some harvesting accounts never advertise in their bio. What they do
instead is join, often for less than a second, and leave. Celeste now calls
out a Visitor (or Nuisance) account that leaves within 10 seconds of
joining, saying what its join check found:

> Brief visit: SomeName - Visitor, 0 days old, left within a second, in 14
> groups, wearing Robot.

It shows in the console, is spoken, and is posted to Discord, to a channel
set for **User Brief Visit** or, if there is none, to the **User Leave**
channel. All of that is on by default. The threshold is in Settings
(`brief_visit_seconds`).

Like the other bot call-outs it takes no action. A new player whose game
crashed on load looks exactly the same from outside.

## Moderation events no longer go missing

- **A second kick of the same person in one check was dropped.** Looking a
  user's history up made Celeste believe an event it had not handled yet
  was already handled, so it was never posted. Looking up someone's
  history from Discord could do the same to anything newer than the last
  check.
- **Events polled while Discord was reconnecting were lost.** They were
  recorded as handled without being posted. They are now held and posted
  in order once Discord is back. A post Discord refuses for good (missing
  permission, deleted channel) is reported in the ops channel instead of a
  log line.
- **`/moderation-log` and `/vrchat-user-info` showed no history.** Every
  warn, kick and ban Celeste recorded was missing from both. New events are
  now linked to the user they are about, and events recorded before this
  version are linked once, on the first launch.
- **Large group-settings changes** built an embed Discord rejects. Long
  lists of changed values are now trimmed, with a line saying how many were
  left out.

## Busy instances

- **Join checks no longer wait on Discord.** Join and leave posts used to
  hold up the checks for the next player, so in a full instance the
  watched-user call-out for the last person in could arrive a minute late.
  Posts now go out in the background, in order.
- **The live player list fits a full instance.** It used to cut off at
  around thirty players. Everyone present is now listed; people who left
  are trimmed first, then links and avatars, and the list says how many
  lines it left out.

## Staying up

- **One unusual line in VRChat's log could stop Celeste reading it** until
  restart. That line is now skipped.
- **VRChat requests have a time limit.** A connection that stopped
  answering used to freeze join checks or audit checks for the rest of the
  session.
- **A request VRChat rate-limits is asked again** after the wait, instead
  of failing.
- **Memory no longer grows with the session.** The console keeps its
  newest 2,000 lines, and catching up with a long VRChat log no longer
  loads the whole file at once.
- **Windows: one name in Japanese, Korean or Chinese** used to load five
  large fonts. Only the one it needs is loaded now.

## Moderation controls

- **An abandoned ban-with-tags dialog, or Celeste closing mid-ban, could
  lock a user** out of being banned or unbanned through Celeste. Those
  records now expire after a few minutes.
- **A timed-ban button on someone already permanently banned** used to
  schedule that ban to be lifted. It is now refused with an explanation.
- **A very long custom timed-ban length** produced a ban that lifted itself
  at once. Lengths over five years are refused.
- **The multi-ban box** no longer reads the first ten letters of a longer
  word as a user id.
- **A timed ban could fail to lift** if Celeste closed at the wrong moment.
- **Two moderators editing the same event's tags** at once no longer lose
  one edit.

## Scarlet import

- A moderator record Celeste created before the import could keep an empty
  Discord link instead of the one Scarlet had. The import now takes
  Scarlet's link in that case; a link already set in Celeste still wins.

## For anyone building Celeste

- Building now needs **Rust 1.95 or newer**.
- Celeste depends on eframe, egui and egui_extras 0.38, and through them
  on wgpu 30. The separate wgpu dependency Celeste used to switch DirectX
  12 on is gone; eframe's wgpu includes it.
- rfd, which draws the file pickers and message boxes, is updated from
  0.15 to 0.18, and sysinfo from 0.39 to 0.40.
- The `celeste-dave` crate is removed. It was an unfinished port of Java
  Scarlet's DAVE library that nothing used: Discord voice encryption comes
  from songbird's own DAVE support, which is unchanged. The `dave.enabled`
  feature flag went with it; nothing ever read it, so a
  `celeste-features.properties` that sets it changes nothing.

## Thanks

To [NekoWhisperer](https://github.com/NekoWhisperer), who ran Celeste on
Windows for days at a time and tracked this down: comparing fresh and
long-running windows in Diagnostics, trying DirectX 12 against OpenGL, in
Windows Sandbox and in WSL, and taking the memory snapshots that showed
what the growth actually was.

## What to watch for

- On Windows, leave Celeste open for a couple of days the way you normally
  would, VRChat included. If it starts lagging, or its memory in
  Diagnostics climbs well past a few hundred MB, send a Diagnostics report
  before closing it.
- Anything that looks or behaves differently in the window: menus that do
  not close after picking an item, the voice picker staying open after a
  choice, layout that has shifted. The interface library moved from 0.31
  to 0.38 underneath.
- Kicks and bans: the ping or name at the top of each thread.
- Events posting late, twice, or not at all.
- Anything that stops posting after Discord reconnects.
