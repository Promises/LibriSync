# Getting started with LibriSync Server

A step-by-step guide for people who have barely used Docker and never used git. It takes
about half an hour, most of it waiting for the first build.

**What you end up with:** a program running on a computer at home that keeps your
Audible, Libro.fm and Chirp books downloaded as normal audio files, with a web page to
manage it and (optionally) the LibriSync phone app connected to it.

## What you need

- **A computer that stays on.** A home server, a NAS that runs Docker (Synology, Unraid,
  …), or a normal Windows/Mac/Linux PC. It needs:
  - about **4 GB of free memory while building** (about 1 GB while running)
  - **10 GB of free disk** for the build, plus room for your audiobooks
- **Your store logins** (Audible, Libro.fm and/or Chirp).

You don't need git or any programming knowledge.

## 1. Install Docker

Docker runs the server in a sealed box, so it can't interfere with anything else on the
computer.

- **Windows or Mac:** install **Docker Desktop** from <https://www.docker.com/products/docker-desktop/>
  and start it. Wait until it says it is running.
- **Linux:** open a terminal and run
  `curl -fsSL https://get.docker.com | sh`, then log out and back in.
- **NAS:** install Docker from your NAS's app store ("Container Manager" on Synology,
  built in on Unraid). You'll need its terminal (SSH) for the steps below.

Check that it works. Open a terminal (**Windows:** PowerShell, **Mac:** Terminal) and type:

```
docker --version
docker compose version
```

Both should print a version number. If the second one says "unknown command", update
Docker.

## 2. Download LibriSync

1. Go to <https://github.com/Promises/LibriSync>.
2. Click the green **Code** button → **Download ZIP**.
3. Unzip it. You get a folder called `LibriSync-main`; rename it to `librisync` and put
   it somewhere convenient, for example `C:\librisync` or `~/librisync`. Inside is a folder
   called `server`.

## 3. Choose where things are stored

The server needs two folders of its own. Make them **outside** the `librisync` folder you
just downloaded, for example `C:\LibriSyncData\config` and `D:\Audiobooks`, so you can
replace the download later without touching your data:

| Folder | What's in it |
|---|---|
| **config** | its database, settings and **your store logins**. Keep it private and back it up. |
| **audiobooks** | the finished books. If you use Audiobookshelf or Plex, point them at this folder too. |

1. In the `server` folder, make a copy of `docker-compose.example.yml` and name the copy
   `docker-compose.yml`.
2. Open `docker-compose.yml` in any text editor (Notepad is fine) and change these two
   lines to your two folders:

   ```yaml
         - ./config:/config
         - /path/to/audiobooks:/audiobooks
   ```

   For example on Windows:

   ```yaml
         - C:/LibriSyncData/config:/config
         - D:/Audiobooks:/audiobooks
   ```

   or on Linux `- /home/me/librisync-data/config:/config` and
   `- /home/me/Audiobooks:/audiobooks`. Only change the part **before** the colon, and use
   forward slashes `/` even on Windows.
3. Change `TZ=Etc/UTC` to your time zone, e.g. `TZ=Europe/Oslo` or `TZ=America/New_York`.
4. **Linux/NAS only:** set `PUID` and `PGID` to your user's ids (run `id` in a terminal and
   use the `uid` and `gid` numbers), so the books are saved as you, not as some other user.

Leave everything else as it is. Keep a copy of your edited `docker-compose.yml` somewhere
safe; you'll need it when updating.

## 4. Build and start it

In the terminal, go to the `server` folder and start it:

```
cd C:\librisync\server          # Windows (use your own path)
cd ~/librisync/server           # Mac / Linux
docker compose up -d --build
```

The **first time takes 10–20 minutes**: Docker downloads its tools and builds the server
from the source code. Lots of text scrolls past; that's normal. When it finishes you get
your prompt back and `docker ps` shows a container called `librisync`.

## 5. Open the web page and create your login

1. Open **<http://localhost:8383>** in a browser on the same computer, or
   `http://<the computer's IP address>:8383` from another device at home.
2. It asks for a **setup code**. That's a security measure, so nobody else on your network
   can claim the server first. Find it with:

   ```
   docker compose logs librisync | grep -i "setup code"
   ```

   (On Windows PowerShell: `docker compose logs librisync | Select-String "setup code"`.)
3. Enter the code, choose a username and a password, and you're in.

## 6. Add your stores

Go to **Accounts → Add account**:

- **Audible:** choose your country, then **Sign in with a code**. The page shows a short
  code. Open the link it shows on any device, sign in to Amazon as usual, and type the
  code. Your password never goes through LibriSync.
- **Libro.fm / Chirp:** your email and password.

The server reads your library straight away. **New purchases are downloaded
automatically.** Your existing library is downloaded gradually: for Audible about 20 books
a day by default, because Audible blocks accounts that download too much at once. You can
follow it under **Activity**, and change the pace under **Settings → Audible pacing**.

## 7. Connect the phone app (optional)

In the LibriSync app on your phone:

1. In the server's web page: **Settings → Devices → Pair a phone**. A QR code appears.
2. In the app: **Settings → Connect to LibriSync Server → Scan QR code**.

Your phone can now browse the server's library, ask the server to fetch a book, and
download finished books onto the phone. This works on your home Wi-Fi. Reaching it from
outside your home needs a VPN or a reverse proxy with HTTPS; see "Behind nginx" in
[README.md](README.md).

## Everyday use

| You want to… | Run this in the `server` folder |
|---|---|
| see if it's running | `docker ps` |
| read what it's doing | `docker compose logs --tail 100 librisync` |
| stop it | `docker compose down` |
| start it again | `docker compose up -d` |

It starts by itself when the computer reboots.

## Updating

1. **Back up your `config` folder** (just copy it somewhere).
2. In the old `server` folder, stop the server: `docker compose down`.
3. Download the ZIP again (step 2), and replace your `librisync` folder with the new one.
4. Put your saved `docker-compose.yml` back into the new `server` folder.
5. In the `server` folder: `docker compose up -d --build`.

Your books, logins and settings live in your own `config` and audiobooks folders, so they
carry over untouched.

## If something goes wrong

- **The build stops with an error about memory** ("killed", "out of memory"): give
  Docker more memory (Docker Desktop → Settings → Resources) and try again.
- **"port is already allocated":** something else uses port 8383. In `docker-compose.yml`
  change `"8383:8383"` to e.g. `"8390:8383"` and open `http://localhost:8390` instead.
- **Books don't appear in the audiobooks folder** and the log says "permission denied":
  fix `PUID`/`PGID` (step 3.4) or the folder's permissions, then
  `docker compose up -d`.
- **The web page asks for a setup code again after a restart:** a new code is printed at
  every start until you've created your login. Read it from the log again.
- **Audible says "throttled":** Audible is limiting your account, usually after many
  downloads in a short time. The server pauses Audible for a day by itself. Don't retry
  by hand; it only makes the block last longer.

Still stuck? Open an issue on GitHub with the output of
`docker compose logs --tail 200 librisync` (check it first for anything private).
