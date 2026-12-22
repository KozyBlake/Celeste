# Celeste 0.43.2-prerelease

This is a test build. Every part of Celeste was read through again, and
this is the full list of what changed since 0.43.1. The Linux version has
been tried on a real group. **The Windows version has been built and its
tests pass, but nobody has used it in VRChat yet.**

**Before you try it, close Celeste and make a copy of your data folder.**
0.43.1 won't offer this build as an update, and once 0.43.2 is finished
this build will offer you that.

If something goes wrong, send the newest file from the `logs` folder inside
your data folder. **Don't send the data folder itself**: it holds your
saved logins.

## The player list

- **Advisories are at the top again.** People whose checks finished after
  they were already in the list stayed where they joined, coloured but
  buried. Each one now moves up as its check finishes. Watched users go by
  their own priority, and new accounts, mixed-character names and other
  advisories come before people with none.
- **Performance ratings have colours,** from green for Excellent to red for
  VeryPoor. They used to take the colour of their row.
- **Starting Celeste in the middle of an instance works properly.** Ratings
  that VRChat's log mentioned before Celeste had signed in are now read
  once it has, and Discord's live player list includes who was already
  there.
- **People already there are called out.** When you start Celeste while in
  an instance, anyone it has something to say about is announced, as if
  they had just joined. This only happens while VRChat is running, so an
  old log never sets it off.
- After VRChat crashes, the people it could see no longer count as present
  in the next instance.
- Join and leave times are short enough to read in a narrow column. Hover
  over one for the full date.
- In a low window, the instance's details make way for the players.
- The last rows can be scrolled to. They used to run on under the status
  bar.

## Avatars

- **Avatar names no longer go missing.** VRChat names someone's avatar just
  before it says they joined, and Celeste dropped it for anyone it had seen
  before, including you in every new instance.
- **Performance ratings work without the long launch command.** The avatar
  databases are used to recognise the avatar, and VRChat to rate it. When
  several avatars share a name and their ratings differ, Celeste says so
  instead of picking one. Private avatars still need the launch command.
- **A slow avatar database holds nothing up.** Joins, alerts and automatic
  bans used to wait behind it, for up to half a minute.
- The same avatar found in several databases counts once.
- With the launch command on, the databases still cover anyone VRChat's log
  never explains, after giving it 20 seconds.
- Only VRChat's five ratings are accepted from a database. Anything else it
  sends is ignored.

## Watching an instance

- **Times are right.** VRChat writes its log in your computer's own time
  zone. Celeste read those times as UTC, so what it saved could be hours
  off. Records made by older versions are not changed.
- **Failed checks are tried again.** If VRChat can't say which groups
  someone is in, the advisory says they haven't been checked yet and
  Celeste asks again.
- **Failed automatic bans are tried again,** when the reason may pass.
- **Closed instances are noticed.** VRChat's list of a group's instances
  can come back incomplete, so Celeste asks about a missing one before
  giving up on it, and one missing from a single answer is no longer
  announced as new when it comes back.
- **VRChat's folder can appear later.** If it doesn't exist when Celeste
  starts, Celeste waits for it instead of giving up until the next restart.
- **An empty world whitelist closes nothing.** Turning it on before adding
  any worlds would have closed every group instance. Celeste now tells you
  it is empty.

## Fake log lines

A world's scripts can write lines into VRChat's log that look like
VRChat's own.

- **A world can't pretend to sign somebody in.** A fake sign-in line naming
  a visitor exempted that visitor from the name checks. Celeste ignores it
  while you are in an instance, and says so in its log.
- **A world can't use up your VRChat requests.** Any number of fake lines
  naming avatars used to be looked up, from the same allowance that bans
  and join checks need. There is now a limit well above what a real
  instance reaches.

## Logging in and starting up

- **Being offline no longer costs you your login.** Only VRChat saying the
  login is wrong clears it, in the setup wizard too.
- If VRChat can't be reached when Celeste starts, it keeps trying.
- **Saved logins survive damage.** Celeste keeps a second copy and uses it
  if the first is damaged. If the file can't be read at all, Celeste leaves
  it alone instead of starting a new one over it. The same goes for the key
  that protects it.
- **Only one Celeste at a time.** A second one on the same data folder says
  why it won't start, instead of both writing to the same files.
- **Closing cleanly.** Logging out of your computer, or closing the
  terminal Celeste was started from, now saves everything first and isn't
  reported as a crash.
- The `logout` command signs you out of VRChat before Celeste closes, and
  stays signed out. The request could be cut off before.
- Resetting a saved login asks first, since it can't be undone.
- Pasting odd text where the bot token goes no longer crashes Celeste.
- The setup wizard's button for the bot's invite link copies it. It only
  said it had.
- Celeste's exit code says whether it started, for scripts and services.

## Your data

- **One bad entry can't empty a list.** Entries Celeste can't read are kept
  as they were, and a damaged file is set aside and replaced from its
  newest good backup. This covers the settings, watch lists, automatic-ban
  groups, staff lists, moderation tags, command permissions, managed
  clients and the bot's own settings.
- **Importing groups adds to your list.** Groups you already have keep
  their notes, tags and messages; an import used to replace them. It then
  says how many were added and how many you already had.
- **Importing from Scarlet is safer.** A damaged list stops it before
  anything changes, damaged records are skipped and counted, and if it
  stops part-way it says so and where your backup is.
- **Moving the data folder is safer.** Celeste closes, copies
  everything once it is all saved, and opens again. It won't write over
  another Celeste folder, and the new folder is only used if every file was
  copied. The old folder is left as it was.
- If the data folder is on a drive that isn't connected, Celeste asks
  instead of quietly starting fresh.

## Discord

Commands and buttons:

- **Commands answer in time.** Discord gives up after three seconds. Bans
  and instance creation now answer first, so a moderator is no longer told
  that something failed when it went through.
- Pressing the button to create an instance twice makes one instance.
- **Private replies stay private,** and replies too long for Discord are
  split up or shortened instead of being refused.
- Suggestions for long watch lists show up in time. Names that aren't known
  yet are looked up afterwards, for the next time.
- Ticket welcome messages longer than Discord allows are split up, and
  ticket name patterns with several choices in them match properly.
- Deleting a moderation tag that doesn't exist now says that. It used to
  say it couldn't be added.
- Making an animated emoji no longer holds up everything else the bot is
  doing.
- Ordinary messages no longer cost a Discord request each to find out
  whether they are in a ticket.

Who can do what:

- **Having a command isn't having the power.** Giving out VRChat group
  roles needs the right to assign roles in the group.
- Celeste won't act on a Discord member who ranks above the moderator
  asking.
- Only Discord admins can change an existing account link for someone else,
  or link the group owner's account for them.
- The menus for removing watched groups, users and avatars, and the forms
  for their notes, check that whoever uses them may run that command.
- Each person has to wait five seconds between attempts to link an account,
  so nobody can use up the VRChat requests that bans and join checks need.

Moderation:

- Requests to approve an automatic ban go out ahead of join and leave
  posts, and are tried up to three times.
- A kick whose details are hidden from you is no longer described as a ban
  in the moderation history.
- Secret staff are never named in a public thread, whoever ran the command.
- A long kick or ban reason no longer makes Discord refuse the action after
  the member has already been told about it.
- The notice about someone who keeps getting kicked gives the period that
  was actually looked at.
- Events read late, after Celeste was closed for a while, are no longer
  treated as if their instance were still open.

## VRChat requests

- One wrong "not found" from VRChat no longer sticks. For your own group it
  made every permission check fail until the cache was cleaned.
- Watched groups that VRChat said don't exist are asked about again, a few
  each time Celeste starts.
- Setting your computer's clock back no longer stalls requests to VRChat,
  as could happen when starting up a dual-boot PC.

## Managed clients

- An instance is only replaced once several checks in a row say it is gone,
  since VRChat's list can come back incomplete.
- A client that keeps failing to launch is no longer retried for ever.
- A client sitting quietly in an instance for a long time is no longer
  taken to be somewhere else.
- A VRChat you started yourself is no longer mistaken for a managed one.
- Saving a client's settings no longer puts back an old instance that
  Celeste had replaced while the form was open.
- Status updates no longer push out the backups of your client setup.
- The Clients tab scrolls when its form is taller than the window.

## Sound, speech and notifications

- **On Linux, Celeste plays sounds itself.** Alert sounds, and speech from
  eSpeak, Flite and Pico, go straight to PipeWire or PulseAudio, and are no
  longer written to the disk. RHVoice, Festival and the rest play their own
  sound, as before. `pw-play`, `paplay` or `aplay` is still used if the
  sound system can't be reached, and `CELESTE_TTS_PLAYER` still picks one.
- **A speech program that hangs is stopped,** so it can't silence every
  announcement after it.
- Skipping an announcement in Discord voice works straight away. The skip
  used to wait in line behind other announcements.
- Announcements and alerts for Discord voice are played from memory.
- **Desktop notifications on Linux no longer need `notify-send`.**

## Animated emoji

- **GIFs are read by a well-tested library.** Some GIFs that came out wrong
  as animated emoji are now right.
- GIFs made to use up memory or time are refused.

## The window

- **Hovering over shortened text shows one box,** not the same one twice.
- **The guided tour's example lists are in the real order,** with
  advisories at the top and people who left at the bottom.
- **Pop-ups fit on the screen.** Long ones scroll, so their buttons can't
  end up out of reach, the guided tour's included.
- **A window left on a monitor that is gone comes back.**
- Player names in more scripts show properly instead of as boxes.

## Downloads

- Downloads from links people give the bot are given up on if they never
  finish.
- More kinds of private network address are refused.

## Building from source

- About 2,000 lines of Celeste's own GIF code are gone, replaced by the
  `image` library. Sound on Linux uses `rodio`, and notifications `zbus`.
- Linux now also needs ALSA's development files: `alsa-lib` on Arch,
  `libasound2-dev` on Debian and Ubuntu.
