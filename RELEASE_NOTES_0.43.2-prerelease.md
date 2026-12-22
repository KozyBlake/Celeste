# Celeste 0.43.2-prerelease

This is a test build. It fixes a lot at once: every part of Celeste was
read through again, and what turned up was fixed. The Linux version has
been tried on a real group. **The Windows version has been built and its
tests pass, but nobody has used it in VRChat yet**, which is what this
release is for.

**Before you try it, close Celeste and make a copy of your data folder.**
0.43.1 won't offer this build as an update, and once 0.43.2 is finished
this build will offer you that.

## The player list

- **Advisories are at the top again.** People whose checks finished after
  they were already in the list stayed where they joined, coloured but
  buried. Each one now moves up as its check finishes. Watched users go by
  their own priority, and new accounts, mixed-character names and other
  advisories come before people with none.
- **Avatar names no longer go missing.** VRChat names someone's avatar just
  before it says they joined, and Celeste dropped it for anyone it had seen
  before, including you in every new instance.
- **Performance ratings work without the long launch command.** The avatar
  databases are used to recognise the avatar, and VRChat to rate it. When
  several avatars share a name and their ratings differ, Celeste says so
  instead of picking one. Private avatars still need the launch command.
- **Starting Celeste in the middle of an instance works properly.** Ratings
  that VRChat's log mentioned before Celeste had signed in are now read
  once it has, and Discord's live player list includes who was already
  there.
- **People already there are called out.** When you start Celeste while in
  an instance, anyone it has something to say about is announced, as if
  they had just joined. This only happens while VRChat is running, so an
  old log never sets it off.

## Watching an instance

- **Times are right.** VRChat writes its log in your computer's own time
  zone. Celeste read those times as UTC, so what it saved could be hours
  off. Records made by older versions are not changed.
- **A slow avatar database holds nothing up.** Joins, alerts and automatic
  bans used to wait behind it, for up to half a minute.
- **Failed checks and bans are tried again.** If VRChat can't say which
  groups someone is in, the advisory says they haven't been checked yet and
  Celeste asks again. An automatic ban that fails for a reason that may
  pass is also retried.
- **Closed instances are noticed.** VRChat's list of a group's instances
  can come back incomplete, so Celeste asks about a missing one before
  giving up on it.
- **A world can't pretend to sign somebody in.** A world's scripts can
  write VRChat's sign-in line naming a visitor, which exempted that visitor
  from the name checks. Celeste ignores it while you are in an instance.
- **VRChat's folder can appear later.** If it doesn't exist when Celeste
  starts, Celeste waits for it instead of giving up until the next restart.

## Logging in and starting up

- **Being offline no longer costs you your login.** Only VRChat saying the
  login is wrong clears it. If VRChat can't be reached when Celeste starts,
  it keeps trying.
- **Saved logins survive damage.** Celeste keeps a second copy and uses it
  if the first is damaged. If the file can't be read at all, Celeste leaves
  it alone instead of starting a new one over it.
- **Only one Celeste at a time.** A second one on the same data folder says
  why it won't start, instead of both writing to the same files.
- **Closing cleanly.** Logging out, or closing the terminal Celeste was
  started from, now saves everything first and isn't reported as a crash.

## Your data

- **One bad entry can't empty a list.** Entries Celeste can't read are kept
  as they were, and a damaged file is set aside and replaced from its
  newest good backup.
- **Importing groups adds to your list.** Groups you already have keep
  their notes, tags and messages; an import used to replace them.
- **Moving the data folder is safer.** The move happens after everything is
  saved, won't write over another Celeste folder, and only takes effect if
  every file was copied. If the folder is on a drive that isn't connected,
  Celeste asks instead of quietly starting fresh.

## Discord

- **Commands answer in time.** Discord gives up after three seconds. Bans
  and instance creation now answer first, so a moderator is no longer told
  that something failed when it went through.
- **Private replies stay private,** and replies too long for Discord are
  split up instead of being refused.
- **Having a command isn't having the power.** Giving out VRChat group
  roles needs the right to assign roles in the group. Celeste won't act on
  a Discord member who ranks above the moderator asking. Only Discord
  admins can change an existing account link for someone else.
- **An empty world whitelist closes nothing.** Turning it on before adding
  any worlds would have closed every group instance.
- **A speech program that hangs is stopped,** so it can't silence every
  announcement after it.

## Sound, notifications and animated emoji

- **On Linux, Celeste plays sounds itself.** Alert sounds, and speech from
  eSpeak, Flite and Pico, go straight to PipeWire or PulseAudio, and are no
  longer written to the disk. RHVoice, Festival and the rest play their own
  sound, as before. `pw-play`, `paplay` or `aplay` is still used if the
  sound system can't be reached, and `CELESTE_TTS_PLAYER` still picks one.
- **Desktop notifications on Linux no longer need `notify-send`.**
- **GIFs are read by a well-tested library.** Some GIFs that came out wrong
  as animated emoji are now right.

## The window

- **Pop-ups fit on the screen.** Long ones scroll, so their buttons can't
  end up out of reach, the guided tour's included.
- **The last rows of the player list can be scrolled to,** and the Clients
  tab scrolls when its form is taller than the window.
- **A window left on a monitor that is gone comes back.**
- **Performance ratings have colours,** from green for Excellent to red for
  VeryPoor. They used to take the colour of their row.
- **Hovering over shortened text shows one box,** not the same one twice.

## Also fixed

Moderation and Discord:

- A kick whose details are hidden from you is no longer described as a ban
  in the moderation history.
- Secret staff are never named in a public thread, whoever ran the command.
- A long kick or ban reason no longer makes Discord refuse the action after
  the member has already been told about it.
- Suggestions for long watch lists show up in time. Names that aren't known
  yet are looked up afterwards, for the next time.
- Each person has to wait between attempts to link an account, so nobody
  can use up the VRChat requests that bans and join checks need.
- Ordinary messages no longer cost a Discord request each to find out
  whether they are in a ticket.
- Events read late, after Celeste was closed for a while, are no longer
  treated as if their instance were still open.
- Making an animated emoji no longer holds up everything else the bot is
  doing.

VRChat:

- One wrong "not found" from VRChat no longer sticks. For your own group it
  made every permission check fail until the cache was cleaned.
- Setting your computer's clock back no longer stalls requests to VRChat,
  as could happen when starting up a dual-boot PC.
- After VRChat crashes, the people it could see no longer count as present
  in the next instance.

Managed clients:

- An instance is only replaced once several checks in a row say it is gone,
  since VRChat's list can come back incomplete.
- A client that keeps failing to launch is no longer retried for ever.
- A client sitting quietly in an instance for a long time is no longer
  taken to be somewhere else, and a VRChat you started yourself is no
  longer mistaken for a managed one.

Safety and the window:

- Downloads from links people give the bot are given up on if they never
  finish, and more kinds of private network address are refused.
- A world can write fake lines into VRChat's log. Any number of them naming
  avatars can no longer use up the VRChat requests that bans and join
  checks need.
- Resetting a saved login asks first, since it can't be undone.
- Player names in more scripts show properly instead of as boxes.

## Please test, on Windows especially

1. Celeste starts, and signs in to VRChat and Discord.
2. In the CLI tab, `tts hello` speaks, on your PC and in Discord voice.
3. The guided tour plays its alert sounds, and every step fits the window.
4. Joining a busy instance fills the player list, with advisories at the
   top.

If something goes wrong, send the newest file from the `logs` folder inside
your data folder. **Don't send the data folder itself**: it holds your
saved logins.

## Building from source

Linux now also needs ALSA's development files: `alsa-lib` on Arch,
`libasound2-dev` on Debian and Ubuntu.
