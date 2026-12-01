# Celeste 0.42.0 (test build)

A reliability release. Most of it is about the moderation side holding up
in a large group: events that could be lost on the way to Discord, the log
listener falling behind in a full instance, and memory that grew for the
length of a session. It also fixes moderation pings, which had never worked.

**This is a test build.** It is published as a pre-release, so the in-app
update check will not offer it. None of it has been run against a live
group yet. Your current version stays a safe fallback: this build adds a
few fields to its data files that older builds ignore, so going back loses
nothing.

## Licence agreement on first start

Celeste is licensed under the PolyForm Shield License 1.0.0, and that licence
only applies to people who agree to it. Until now nothing in the app said so.
Celeste now asks once, before anything else runs, with a short plain summary
of the terms and a link to the full licence (a copy is also saved in the data
folder as `LICENSE.txt`). "I don't agree" closes Celeste.

Everyone sees this once, including existing users. Updating Celeste does not
ask again; only a change to the licence itself does. Without a screen, start
Celeste with `--accept-license` or set `CELESTE_ACCEPT_LICENSE=1`. On Linux
the dialog uses zenity, or kdialog where zenity is not installed; with
neither, use the same flag.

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

## What to watch for

- Kicks and bans: the ping or name at the top of each thread.
- Events posting late, twice, or not at all.
- Anything that stops posting after Discord reconnects.
