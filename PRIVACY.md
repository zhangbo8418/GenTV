# Privacy

English · [简体中文](PRIVACY.zh-CN.md)

This page describes the network use of official GenTV builds. Builds made from this source without a configured GenTV API base, including forks, never contact the GenTV service.

GenTV has no accounts or advertising. Neither the TV app nor the phone app bundles analytics or advertising SDKs, and neither collects usage statistics, advertising IDs, OAIDs, MAC addresses or device identifiers.

## GenTV TV

| Request | When | What is sent |
|---|---|---|
| Update check | At most once a day from the home screen, or when you select *Check for updates* | The request and an app version in the `User-Agent` header |
| Update download | Only after you choose to download | The request for the release file. The APK's SHA-256, package name and signing certificate are verified before Android asks you to confirm installation. |
| Online wallpapers | While the home screen shows online wallpapers | Requests for the wallpaper list (refreshed about every six hours) and the images. Downloaded images are cached on the TV. |
| Default wallpaper | Once, the first time Home opens after a fresh install | Requests the wallpaper list and its first kitten video, saved as a local wallpaper. An update, or a TV where a wallpaper was already chosen, makes no request. |
| Share codes | When you add a share code from your phone, enter one on the TV, or delete one of yours | Adding sends the name and link you entered and this TV's random share key; entering sends only the code; deleting sends the code and the share key. |

## GenTV Remote (phone)

| Request | When | What is sent |
|---|---|---|
| Update check | At most once a day when the app starts, and when you select *Check for updates* in Settings | The request for the update list |
| Update download | Only after you choose to download | The request for the release file, verified by size and SHA-256 before installation |
| Feedback | Only when you submit the feedback form | Your message and feedback type, the page you sent it from, an email address if you enter one, phone model, Android version, app version, a random install ID and any log or screenshot you choose to attach |



## Data that stays on your devices

TV connection keys, backups, restore records, operation history and desktop drafts stay on the phone unless you choose to export or share them. Shared reports are redacted before export. The phone talks to your TV directly over your local network after you authorise ADB.

The TV app’s local ADB activation connects only to the TV’s loopback address after your confirmation, to enable the child timer accessibility service. Its separate ADB key stays in the TV app’s private, backup-excluded storage. The previous service settings are recorded locally for recovery and are not sent to GenTV servers. This feature does not start network debugging or grant the app general permission to write secure settings. Network debugging can be turned off afterwards.

## Optional Private DNS filtering

If you enable ad filtering in GenTV Remote, the app configures the TV to use AdGuard DNS (`dns.adguard-dns.com`). The TV then sends DNS lookups to that third-party provider, which can see the queried domain names and the connection source IP. Those lookups are not sent to the GenTV service. Filtering depends on the provider and the app; it does not remove every in-app ad. The previous DNS settings are recorded for restoration.

## Retention on the GenTV service

- Feedback is kept for 30 days and then deleted.
- A share code keeps its name, link, creation time and a SHA-256 of the share key; not the key itself, an IP address or a device identifier. Deleting it on the TV that created it removes it from the live database at once. Anyone who enters a code sees its name and link, and four-digit codes can be tried one by one, so do not use share codes for private links.
- Usage statistics and events sent by older app versions are still pruned under their original retention periods (events 30 days, daily per-installation activity 400 days); current versions no longer send them.
- The server backup tool keeps the latest 14 database snapshots. A snapshot can still contain records removed from the live database until that snapshot expires; live-database deletion does not immediately remove those backup copies.
- As with any network connection, the service sees the IP address of each request. GenTV does not store it in feedback records.

Home no longer performs built-in weather requests or IP-based city lookup. Independent weather plug-ins retain their own networking and data handling; removing the built-in Home feature does not change those plug-ins. For TVs still on version 3.7.18, which identified the weather city from the connection's public IPv4 address, the GenTV service keeps answering that lookup: it forwards the address to AMap's IP location API and returns a city, keeping only a bounded six-hour city cache indexed by an ephemeral keyed hash, without persistent IP storage. The lookup will be withdrawn once those TVs have updated.

If the primary update check fails, GenTV requests the backup update configuration from GitHub. The backup's signed APK is also downloaded from GitHub. GitHub receives normal request metadata, including the connection IP address and the app-version User-Agent. The same package, hash and signature checks apply.

The [server source](server/wallpaper/) shows exactly what is stored.

## Contact

For questions or deletion requests, email [support@gentv.me](mailto:support@gentv.me). Email is the only way to reach GenTV about data. Feedback is not linked to an account, so a deletion request should include enough detail (for example the email address you entered) to find it.

The aerial screensaver downloads videos directly from sylvan.apple.com (Apple), which receives normal network request metadata including your IP address. It opens when you press Back on Home or leave Home idle for the selected interval (2 minutes by default). Video requests stop when the screensaver closes; the desktop uses image wallpapers. No video files are bundled. Complete videos and interrupted downloads are stored privately on the TV, sharing a 512 MiB budget and at most two video slots; each video is smaller than 256 MiB. Startup and download maintenance remove oldest cached videos when limits are exceeded, without deleting a file in active playback. Only one resumable partial is kept; stale partials older than seven days and invalid or redundant files are removed. Downloads reserve at least 64 MiB of free disk space. Cached videos play locally in shuffled rounds. Later entries reuse existing videos, resume interrupted downloads and fill unused slots without repeatedly replacing a full cache.

Automatic online wallpaper rotation caches images privately up to 64 MiB. Rotation reads local images; new image response bodies have a 16 MiB budget per 24-hour window, including failed transfers. Manifest checks use ETag at six-hour intervals after success. Download history, failure cooldowns and traffic budgets are stored only on the TV and survive app restarts.

A configured server may redirect public indexes, wallpaper and icon files, extension artwork and APK downloads to a storage provider. The provider receives normal request metadata, including the device’s public IP address. Installer checks still apply.

Opening the online wallpaper chooser requests the configured service's image list. Browsing downloads previews or original images into a separate private temporary cache up to 64 MiB. Applying an image saves a private local copy as a custom wallpaper for offline use. These user-initiated downloads are separate from the automatic rotation budget.

## Desktop content (source preview)

After you explicitly allow a compatible installed app, GenTV binds its local content service while its first-row icon is selected. The request contains the declared launch component, language and available layout size; Android also identifies the calling app. Content and images remain in memory, expire, and are not included in GenTV statistics or desktop exports. GenTV does not download arbitrary network URLs from this protocol. The extension may have its own network use, account and privacy policy; access to its private data requires its separate authorization. Display permission is stored locally, bound to the app identity and service, and can be revoked in Desktop content settings. The offline reference app contains only fictional data.
