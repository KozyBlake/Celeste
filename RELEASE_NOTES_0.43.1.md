# Celeste 0.43.1

A security release. Most of it came from a code review and from looking at
Celeste the way someone trying to cause trouble would look at it. The
biggest find is that a VRChat world can write lines into VRChat's log that
look exactly like VRChat's own, and Celeste reads joins and leaves from that
log. Nothing in this release changes how Celeste looks or how you use it,
apart from one new setting and a few new call-outs.

Updating is safe in both directions: this version adds one setting and one
small file (`staff_list.names.json`) that older builds ignore.

## Fake lines in the VRChat log

Celeste learns who joins and leaves an instance by reading VRChat's log
file. A world's scripts can write to that same file, and what they write
looks exactly like VRChat's own lines: one world was seen writing its
own lines at the same level VRChat uses for joins. So a world,
or a prefab inside it, can write a line saying someone joined who never
did, or that everyone left. Its author can add that at any time with a
world update. Visitors can't do it; avatars have no way to write to the
log.

Celeste now keeps that from leading anywhere serious:

- **Auto-close asks VRChat first.** Closing an instance kicks everyone in
  it, so before closing the bot's own instance Celeste now checks VRChat's
  own count of who is in it, which a world can't touch. If VRChat says
  anyone else is there, or doesn't answer, the instance stays open.
- **Auto-ban can ask a moderator instead.** A new setting, "Auto-ban: ask a
  moderator in Discord instead of banning" (in Integrations), posts the
  player to the Instance Enforcement channel with a **Ban user** button
  rather than banning them, and the moderator who presses it needs their
  own permission to ban. It is off by default, so auto-ban works as before
  until you turn it on. If it is on and Celeste has nowhere to ask, it says
  so and bans nobody.
- **A world can't pass itself off as your group's instance.** A fake line
  saying you had joined your group's instance would have sent that world's
  joins and leaves to your Discord channels and into your records. When the
  log says you joined your group's instance, Celeste now asks VRChat
  whether that instance really is your group's, and if VRChat says no,
  nothing from it is posted or kept. If VRChat can't be reached, Celeste
  trusts the log as before, so an outage doesn't switch monitoring off.
- **A crowd that can't exist stops automatic bans.** When the log shows
  more people in an instance than VRChat lets into one, something other
  than VRChat is writing to it. Celeste says so, plays the alarm, and holds
  back automatic bans until you change instance.

## Lookalike names

The mixed-letter alert catches a name that borrows letters from another
alphabet, such as a Greek α among Latin letters. It could not catch a name
made only of Latin lookalikes: fullwidth `Ｃｈｕｒｃｈ`, `ɑ` in place of `a`,
a capital `I` in place of `l`. Celeste now compares each joining name, the
way it looks, with the names of your staff and of the people on your
watched-users list. When a different account's name looks the same, the
advisory says "Name looks like staff member Church" and the join call-out
says it too, after the mixed-letter tone.

A name with invisible characters in it, such as zero-width spaces or the
characters that flip text direction, is flagged as "Hidden characters in
name". Those characters let a name look like someone else's while being a
different name.

Celeste learns what each staff member's name looks like when they join,
and keeps that in `staff_list.names.json`. Both alerts follow the existing
mixed-character settings.

## Security and privacy fixes

- **Webhook addresses stay private.** `/aux-webhooks` listed each webhook's
  full address, token included, in a reply everyone in the channel could
  read, and anyone holding that address can post as the webhook. The list
  now shows only each webhook's number with the token hidden, and the
  command's replies, like `/discord-member-action`'s, are seen only by the
  moderator who ran it. Discord makes every reply after the first follow
  the first one's visibility, so these commands had been asking for
  private replies that were in fact public. **If you have ever listed
  webhooks in a channel others can read, make new ones.**
- **Names starting with a dash are spoken, not obeyed.** The speech engines
  on Linux and macOS take the text to speak from their command line, where
  anything starting with `-` is read as an option. A display name such as
  `-w/some/path` made eSpeak write a sound file to that path instead of
  speaking, and a name that was only an option silenced that call-out
  entirely. The text now always reaches the engine as text, for both the
  desktop and Discord voices. Windows was never affected.
- **The saved login is readable only by you.** The encrypted store holding
  the VRChat login and Discord token sits next to the key that opens it,
  and on Linux and macOS both were readable by every account on the
  machine. They, and the snapshots made of them, are now owner-only, and
  files left by older versions are tightened when Celeste starts. Windows
  already keeps them private to your account.
- **Celeste never pings everyone.** Some of what Celeste posts to Discord
  was written by other people, such as a moderation description, and an
  `@everyone` in it would have pinged the whole server whenever the bot
  had that permission. Messages now only ping the users and roles they
  name on purpose.
- **The saved login is private on Windows too, wherever it is kept.** A
  data folder inside your Windows user profile was already private to you.
  One elsewhere, such as `C:\Celeste`, let other accounts on the PC read
  it. The saved-login files there now allow only your account.
- **A provider can't swamp avatar search.** Replies from avatar search
  providers are limited to 32 MB, where five thousand results come to a
  few megabytes, so a broken or hostile provider can no longer make
  Celeste read an endless reply into memory.

## A deeper security pass

- **IDs can't redirect a VRChat request.** Celeste builds VRChat addresses
  by pasting IDs into them, and IDs come from places it doesn't control:
  the log (which a world can write to), avatar search providers, and what
  moderators paste. An "ID" holding `/../` could turn one request into
  another, such as an unban into a `DELETE` on a different endpoint. Every
  request is now refused before it is sent if an ID would change where it
  goes, and the log reader no longer believes a join, leave or spawn line
  whose ID isn't plain letters, digits, `_` and `-`.
- **Everything Celeste saves is private to your account** on Linux and
  macOS: webhook addresses, linked accounts, moderation records, watched
  lists, backups and logs, not only the saved login. Files left readable
  by an earlier version are closed up when Celeste starts. Only Celeste's
  own files are touched, never anything else in the data folder.
- **The key to your saved logins moves into the system keyring** (GNOME
  Keyring or KWallet, Windows Credential Manager, the macOS Keychain) when
  there is one, so a copied data folder is useless on its own. The move
  happens once, and only after the keyring has given the key back
  unchanged. If the keyring is locked later, Celeste won't start and says
  why; it never makes a new key, which would lock you out of the saved
  logins. On a computer with no keyring, nothing changes. To keep the key
  in a file (a headless server, say), start Celeste with
  `CELESTE_KEY_STORAGE=file`.
- **Some settings can only be changed on the computer running Celeste**:
  the translation server and its key, the custom avatar search providers,
  and "Auto-ban: ask a moderator". From Discord they could send your notes
  or every avatar name Celeste sees to a server of someone's choosing.
- **Private replies stay private.** `/staff-list`, `/secret-staff-list`
  and `/export-log` used to answer where the whole channel could see.
- **Names can't become links.** VRChat names may contain brackets, and in
  Discord `[text](address)` turns into a link. Names in audit posts,
  moderation history, staff lists, search results and ban messages are
  now escaped, so a name can't plant a disguised link in your channels.
- **Avatar search providers can't plant links either.** A result whose ID
  isn't a real VRChat ID is dropped.
- **Downloads go where they were checked.** Imports and emoji downloads
  connect to the exact address that passed the "public address" check, so
  a hostile DNS server can't swap in a machine on your network. Imports
  must use `https://`. Avatar search providers must too, unless they run
  on your own computer.
- **A managed client isn't restarted on the log's word alone** when VRChat
  can confirm it is in its assigned instance. Fake lines from a world could
  otherwise restart it until restart protection gave up on the slot.
- **Smaller limits:** log lines over 1 MiB are skipped rather than read
  into memory, Discord imports over 16 MB are refused, record file names
  can't be Windows device names or hidden streams, and VRChat is only
  launched into locations shaped like an instance.

## Moderation fixes

- **A timed ban no longer lifts a newer ban.** If a timed ban was lifted
  early by hand and the person was banned again later, the old timer
  still ran out and unbanned them. A manual unban now cancels the timer,
  and a timer only ever lifts the ban it was set for.
- **Auto-ban doesn't guess about roles it can't see.** When VRChat's reply
  described a member's role without its permissions, auto-ban treated it
  as a role with no permissions at all, so a group moderator could be
  banned. It now treats that as unknown and leaves the person alone.
- **Auto-close needs to see the instance empty.** A bot instance could be
  closed because the player list had just been cleared, during a rejoin
  or a log switch, rather than because everyone had gone. Celeste now
  only counts an instance as empty when it can see you in it.
- **Account links stay straight.** Linking a new VRChat account left the
  old one still linked to your Discord account, and unlinking an old
  VRChat account could remove the link you were actually using. Each
  account now has one link at a time, and unlinking only touches the link
  you named.

## A record that won't open is kept, not erased

If a saved record, such as a user's moderation history or `global.json`,
could not be read, Celeste carried on as if it were empty and then saved
over it, losing everything in it. A file that is not valid any more is
now set aside as `<name>.unreadable-<date and time>`, with a note in the
log, and the record starts again. A file that can't be opened at all,
because of its permissions or a disk error, is never written over.

## Reliability

- **Old joins after a failed read are history.** If the VRChat log could
  not be read on the first try, Celeste decided it had caught up, so when
  the read worked the joins already in the log came through as live:
  call-outs, alerts and Discord posts for people who had joined earlier.
- **The audit log keeps going.** A Discord reconnect at the wrong moment
  could stop the group audit log poller for good. And an entry that
  arrived as Discord disconnected was marked as handled without ever
  being posted; it is now held and posted once Discord is back.
- **No more leftover speech files.** Every spoken call-out on Linux left a
  `celeste-tts-*.wav` file in the temporary folder, and Discord voice
  left one whenever it could not join the channel. They are now deleted
  once played, skipped or abandoned. Existing ones can be removed with
  `rm /tmp/celeste-tts-*.wav`.
- **A failing avatar search provider backs off properly.** Each retry
  reset its failure count, so a dead provider was tried again after its
  first, shortest wait every time. It now waits longer after each
  failure, up to two hours. Results are now kept for the 64 most recent
  searches rather than every search of the session.
- **Players don't carry over between instances.** When you left an
  instance without VRChat logging a leave for everyone, which is usual
  after a disconnect or a kick, those players still counted as present
  in the next one.

## The mixed-letter alert says who joined

A name that mixes alphabets, such as `hαrm342` with a Greek α, used to get
a call-out of its own, "Mixed-letter name joined. Check nameplates.", which
left you to work out who it was. It is now part of the ordinary join
call-out, after the mixed-letter alert tone, so the name is said once with
everything else known about the account: "harm342 joined the lobby. Greek
letters in name. Watched group: Raiders." The name is read as it looks on
the nameplate, which is what you will be looking for. The advisory in the
window names the alphabet too, as "Mixed-character name (Greek)".

Every alphabet counts, not only the ones with letters that look Latin, so a
name such as `Blakeさくら` is read out as "Blakesakura joined the lobby.
Japanese letters in name." The name is spoken in Latin letters so an
English voice can say it, the same way every other call-out already
handles names. An account that is also Nuisance rank gets the nuisance
siren instead of the mixed-letter tone, since only one plays.

Because it is now part of the join call-out, it comes after the account's
profile and groups have been looked up, usually a second or two after the
join rather than straight away.

## Column headings respond to clicks again

Clicking a heading in the Instance table to sort by it, Acc-Age included,
did nothing, and right-clicking a heading for "Default order" or to hide
and show columns did nothing either. The headings sat inside the handle
that lets you drag columns around, and that handle caught every click
before the heading could see it. The whole heading cell now takes the
click: left-click sorts (again to reverse), right-click opens the column
menu, and dragging still moves the column.

## The tour catches up

The guided tour (Help → Guided tour) had not changed since before the bot
call-outs arrived. The busy demo instance now includes an account with a
bot service in its bio, so the tour shows and speaks the bot-indicator
call-out the way a real join would. The tour also explains all three
bot checks (bio, rejoin cycling and brief visits), points to
`bot_bio_markers.json` for editing the bot list, and mentions the graphics
and performance sections in Diagnostics. The mixed-letter demo uses the new
wording described above.

## Discord posts that never arrived

Discord refuses a whole post when one of its fields is empty or longer
than 1024 characters, and three of Celeste's posts could do that:

- **Video loads never posted.** The post always had a "Video Title" field,
  but Celeste never knows the title, so the field was always empty. It is
  now left out, and a very long video URL is shortened rather than costing
  the post. A URL can no longer break the post's formatting either.
- **Avatar switches failed when avatar search found a lot.** Every matching
  avatar ID was listed, and a common avatar name can match thousands. The
  post now lists as many as fit, watched avatars first, and says how many
  more there were.
- **"Watched Moderation" failed for entries with no tags or no message.**
  Those fields now read "(none)".

## Smaller fixes

- **The live player list in Discord stops growing.** It kept every player
  who had ever left an instance, and kept each instance's list after the
  instance closed. It now keeps the 200 most recent departures and forgets
  an instance once it closes.

- **A moderation thread keeps its moderator line.** Adding a tag, editing
  the description or redacting an event rebuilt the thread's first message
  from scratch: the line naming the moderator disappeared, and the message
  said "Unclaimed" even for a ban issued through Celeste. It now keeps both.
- **The mobile companion's settings are gone.** Its relay stopped working,
  and nothing in Celeste used the fourteen settings it left behind, one of
  which still pointed at the old relay's address. Their values stay in
  `settings.json` untouched.
- **Brief-visit settings name both ranks.** The brief-visit call-out covers
  Nuisance accounts as well as Visitors, and its settings now say so.
- **Scarlet's MIT notice travels with Celeste.** Celeste is a rewrite of
  Scarlet, and Scarlet's MIT Licence asks for its copyright notice to be
  kept with every copy. It is now in `LICENSES/Scarlet-MIT.txt`, built
  into Celeste under Help → Credits / About Celeste, saved next to
  Celeste's licence in the data folder, and packed into the AppImage.

## Thanks

To [The Witch Of Envy](https://github.com/thewitchofenvysatella), whose
suggestion to name the alphabet in a mixed-letter name led to that alert
saying who joined.
