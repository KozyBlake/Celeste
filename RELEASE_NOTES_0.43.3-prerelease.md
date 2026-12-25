# Celeste 0.43.3-prerelease

A raid alert, and fixes for everything a full review of Celeste turned up:
switches and commands that did nothing, ways for a world or a player's name to
slip past the checks, and ways to lose data.

Copies of your data go in the `backups` folder before anything is changed, as
always. If something goes wrong, send the newest file from the `logs` folder
inside your data folder. **Don't send the data folder itself**: it holds your
saved logins.

## Look at these first

- **Turning off auto-invite now turns it off.** Everyone who linked their
  VRChat account was sent a group invite whatever the switch said. If you
  want the invites, check that "Auto-invite to VRChat group when the verified
  role is added" is on.
- **Allowing `*` no longer includes `/celeste-discord-permissions`.** Anyone
  allowed everything could give themselves the permission to ban. Discord
  admins can still use it, and you can allow it by its own name.
- **A denial wins.** If one role allows a command and another denies it, it is
  denied. "Everything except" rules work too: allowing `*` and denying
  `/watched-group` used to still allow `/watched-group import`.
- **A rule for `@everyone` counts now.** It was saved, answered with "Set" and
  then ignored. It comes after every other rule, so a role you allowed
  something keeps it. Look through yours with `/celeste-discord-permissions
  list` before you update: anything you once allowed `@everyone` takes effect.
- **`/vrchat-animated-emoji from-url` takes any link only from server
  admins.** A website sees where Celeste connects from, so for anyone else
  you allow it is Tenor, Giphy, Imgur, 7TV, BetterTTV, FrankerFaceZ and
  Discord. `from-file` works for everybody as before.
- **Invite the bot again if you want it to kick, ban or give roles in
  Discord.** The invite link left those three permissions out. Its role also
  has to be above the member role.
- The ticket message and "contact an administrator" text no longer come with
  one server's own rules in them. Ones you wrote yourself are kept.

## New: raid alert

- **One alert for a raid, in place of dozens of callouts.** When ten or more
  new or low-rank accounts join within 30 seconds, Celeste plays the siren
  and says so once. Their own callouts are left out, including any still
  waiting to be read. Watched users, watched groups, lookalike names and
  automatic-ban matches are always called out.
- **Show only raiders.** During a raid, a line above the player list says how
  many raiders are still here, were kicked or have left. Its button lists
  just those accounts by name, so you don't have to click on something that
  won't stand still.
- **A list of everyone in it,** in the `raids` folder of your data folder
  and in Discord once it is over, ready for `/vrchat-user-ban-multi`. A big
  one is split into parts that fit the form. Look through it first: a real
  newcomer can be caught up in a raid.
- It is over after three quiet minutes, or an hour at most. One newcomer
  arriving late doesn't keep it going or end up on the list.
- Closing Celeste in the middle of a raid posts the list first.
- If a world has been caught writing fake join lines, the list isn't posted
  to Discord, since people could be named in it who were never there.
- In Discord it has its own event, Raid Alert, and goes to the Instance
  Enforcement channel if you don't choose one.
- Celeste never acts on a raid by itself. The alert, its callout and the
  number of accounts are in Settings under Notifications.

## Switches and commands that now work

- **Desktop notifications** for every event that has a switch, on Windows
  too.
- **The daily moderation summary and the list of outstanding moderation** are
  posted at the time you set, to the channels you choose for them. The reply
  says when the first one comes, and warns you if it has no channel. If
  VRChat or Discord doesn't answer, it is tried again every five minutes, and
  a report never shows zeros for what it couldn't read.
- **Action Failure** posts when Celeste couldn't do something it does by
  itself: an automatic ban, lifting a timed ban, or closing an instance. Bans
  that fail close together are one post, not one for each join.
- **New Discord accounts are flagged.** `/set-discord-account-age-alert`
  posts to the Discord action-log channel. When many join within a minute,
  the first is posted at once and the others together.
- **Giving someone the verified role invites them,** if auto-invite is on and
  their account is linked.
- "Announce when a verified member is auto-invited" posts to the Discord
  action-log channel.
- "Advisory: votes-to-kick" marks the player's row.
- "Bundle Instance Kicks" puts a kick in the thread of the ban it came with.
- "Colour section headers with accent" does.
- Three switches with nothing behind them are gone: "Show UI during load",
  "Attempt avatar image match" and "Discord moderation prompt shown".
- So are the settings left over from parts of Scarlet that Celeste doesn't
  have: evidence capture, advisory translation, VRChat report templates and
  training mode, with `/set-training-channel`. Evidence that came over from
  Scarlet still shows in `/vrchat-user-info`.

## Harder to slip past

- **A world can't talk Celeste out of your instance.** A fake line saying you
  had moved used to stop Discord posts and automatic bans. Celeste now goes
  back as soon as the log shows you never left. A world can't make someone
  else "you" either, or hide a real crash behind a fake quit.
- **"Can't tell" is never taken as "no".** If VRChat changes how it says which
  roles, groups or rank someone has, Celeste doesn't ban on it, asks again,
  shows "Groups not checked yet", and tells your moderators about a ban it
  couldn't decide on.
- **One crash can't stop the alerts.** Celeste carries on with the next player
  and says that something went wrong.
- **Names written in lookalike letters are caught,** when all of them are
  Cyrillic, circled or boxed. A name isn't flagged just for being in
  Cyrillic, and how names are spoken hasn't changed.
- **The pronoun check makes fewer mistakes.** `she/her spicy` and
  `she/they, mango diet` pass. `k y s`, a Cyrillic letter in it, and
  `vrc.group` or `twitch.tv` links don't.
- **A profile that couldn't be read is asked for again.** The rank used to
  stay Unknown, with no warning for the account and no count towards a raid.
- An avatar with " to avatar " in its name shows up like any other.
- `[[` in a name no longer garbles the callout.
- Fake video, print and emoji lines no longer hold up the checks on people
  joining.
- A player's name can't show up as a date in Discord.
- Only people who can post in a moderation thread can open the profile and
  groups saved with it.

## Your data

- **One damaged timed ban no longer makes the others permanent.** A timed ban
  also keeps its end if Celeste stops at the wrong moment, or if timed bans
  are turned off later.
- **Timed bans go by VRChat's clock.** On a PC whose clock was more than two
  minutes slow, they were never lifted. If someone is banned again after a
  timed ban, that ban stays, and Celeste says so when the time is up.
- **Dragging a number in Settings is one save, not dozens.** Backups also
  keep one for each of the last seven days.
- **A PC clock that was ahead** no longer spoils backups, saved profiles, the
  daily reports or the raid alert.
- A watched entry with a mistyped id stays in the file instead of vanishing.
  Spaces and links pasted around an id are taken off.
- Importing a watch list knows Celeste's own types, and says how many rows
  were left out.
- Settings files saved by Windows editors that add a hidden mark can be read.
- Number limits hold for changes from Discord and by hand too.
- Celeste no longer deletes its own log at startup when old Scarlet logs are
  in the folder.
- An empty `CELESTE_GLOBAL_PW` is ignored. It cost you every saved login.
- A damaged pronoun or bot-marker list comes back from your last backup.
- Old raid lists and crash reports are cleaned up.

## Discord

- **Lists show names first,** for members, bans, invites, join requests and
  the watch lists. The group's lists can go up to 1,000 people.
- **"No avatars matched" means that.** When the avatar databases are down it
  says so.
- **Suggested and Watched Moderation posts say what they are,** with the
  player's name beside it.
- New descriptions are limited to what fits in the moderation thread. Longer
  ones were saved and never shown. One you already have can still be edited
  whole.
- `/fix-audit-thread` makes a new thread when the old one was deleted.
- `/discord-user-info` shows that person's permission roles, not yours.
- Linking an account no longer says a role couldn't be given when none is
  set, and the settings say who can link.
- A bulk ban counts a player as already banned only when they are.
- A timed ban under a minute shows its seconds.
- One health alert Discord won't take no longer blocks the ones behind it.
- **Players can't slip links into your channels.** Pronouns, a name, a
  profile or an avatar's description could be written so that part of a
  post became a link of the player's choosing. They are shown as plain text
  everywhere now.
- **A `0` for "none" in the member role setting works.** Linking an account
  never answered anyone while it was there. A `0` for a channel in a
  settings file edited by hand is taken as none too.
- **An open form stops working when the permission is taken away.** The
  forms and menus for Celeste's settings, the ticket message and the watch
  lists check again when they are used. Someone who had lost their role
  could still save one they had left open.
- When VRChat is down, replies and the log say so in one line instead of
  showing its whole error page.

## The window

- **A ban, unban or invite that fails says so in a message.** It was only in
  the CLI tab, which can be hidden.
- **Skip voice skips one announcement,** as it already did in Discord voice.
- Importing an archive no longer freezes the window, and one with many
  folders is quick.
- Instance names can have 32 characters in any script.
- Someone who was kicked says so in the Left column.
- Staff groups have their own heading in the watched-group panel.
- On Linux, if Vulkan fails Celeste tries OpenGL before giving up.
- On Windows, names in your own language are read out in it.
- Pressing "View avatars" again and again no longer costs new VRChat
  requests each time.
- **The guided tour has a raid example,** and much more happens in the
  quiet and busy ones. Its list no longer jumps at every join and leave.

## Staying up

- **If one of Celeste's background jobs crashes, it is started again.** Until
  now it stayed stopped, with nothing in the window to say so.
- **One odd field from VRChat no longer costs the whole profile,** or stops
  the audit posts.
- Opening VRChat for a new instance no longer holds up audit posts.
- If this PC's clock was far ahead for a while, group events are read again
  as soon as it is right. They used to be skipped until that date came
  round.
- A damaged `.7z` is refused instead of crashing Celeste.
- A crafted answer from an avatar database, or a crafted watch list, can no
  longer crash Celeste. Neither can an avatar database address with an odd
  character in it.
- Everything Celeste reads from outside was fed millions of damaged and
  made-up versions of itself: VRChat's log and answers, watch lists,
  archives, GIFs, Discord input and player names.

## For people who build it

- `.7z` files are read by `sevenz-rust2`, which is looked after; the one
  before it no longer is. With that, 11 fewer packages are built in.
- `url` and `rustix` are updated for published security warnings. The rest are
  in the libraries for Discord's encrypted voice and wait for a new version of
  those; `rust/.cargo/audit.toml` lists them.
- On GitHub, a separate check runs the tests on Linux, the lints, and a look at
  the libraries for new security warnings. Releases don't wait for it.
- Only the last step of a release may change the repository. The tools that
  make the AppImage and the GitHub actions are fixed versions.
