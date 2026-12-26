---
title: "Container (headless)"
description: "Run a game with no screen and nobody at it, from Docker or Podman."
icon: "server"
---
The image runs Cordial on a hidden display inside the container. It downloads Roblox, joins the game you name, and starts again if the game crashes. It has no launcher window, so everything is set on the command line.

It is for x86-64 and ARM64, and contains no Roblox code: the first start downloads Roblox's Android build into your volume and checks that Roblox signed it, as the launcher does.

<Note>

The first image comes with the release after 0.37.3. Until then, [build it yourself](#build-it-yourself).

</Note>

## Set it up

<Steps>
<Step title="Sign in once">


Start it with VNC turned on:

```bash
docker run --rm -it --name cordial-signin -e CORDIAL_VNC=1 -p 127.0.0.1:5900:5900 \
    -v cordial:/data ghcr.io/luohoa97/cordial
```

Open `127.0.0.1:5900` in a VNC viewer and sign in. **Quick Sign-in** is the easiest: it shows a code to enter in the Roblox app on your phone. Then stop it with `docker stop cordial-signin`. On a server, reach the port through SSH first: `ssh -L 5900:127.0.0.1:5900 your-server`.


</Step>
<Step title="Run a game">


```bash
docker run -d --name cordial --restart unless-stopped --device /dev/dri \
    -v cordial:/data ghcr.io/luohoa97/cordial --place-id 1818
```

The number in a game's web address is its place ID. Leave out `--device /dev/dri` on a machine with no GPU.


</Step>
<Step title="Check on it">


`docker logs -f cordial` shows what it is doing. `docker stop cordial` ends the game properly.


</Step>
</Steps>

<Warning>

**The VNC view has no password.** Anyone who reaches the port controls your signed-in account. Keep the `127.0.0.1:` in the command, and leave VNC off once you have signed in.

</Warning>

<Warning>

**The `/data` volume holds your login in a plain file**, because a container has no keyring. Anyone who can read the volume can take the account. Do not share it or put it in an image.

</Warning>

Podman takes the same commands. With Docker Compose:

```yaml
services:
  cordial:
    image: ghcr.io/luohoa97/cordial
    command: ["--place-id", "1818"]
    restart: unless-stopped
    devices: ["/dev/dri"]
    volumes: ["cordial:/data"]
volumes:
  cordial:
```

## Options

Anything after the image name goes to `cordial --play`: `--place-id N`, `--profile NAME` and `--set KEY=VALUE`, all described in [Start a game from the command line](/partydeck#start-a-game-from-the-command-line). Run several accounts as several containers, each with a volume of its own.

| Variable | What it does |
|---|---|
| `CORDIAL_VNC=1` | Show the display over VNC on port 5900, with no password. |
| `CORDIAL_LOG` | What to log, for example `info,input=trace`. |

It exits with the same status as `cordial --play`. The ones to know: `1` the game crashed or could not start, `3` another container is using this profile, `4` there is no Roblox build and it could not download one.

## What it needs

At Roblox's sign-in screen it used about 0.6 GB of memory and a quarter of a CPU core with a GPU, and 0.8 GB and more than two cores without one. A small game (Crossroads) took 1.3 GB; most need more. The image is about 1 GB, and Roblox adds about 460 MB to the volume.

<Accordion title="The GPU is not used">


The log names the GPU on a line starting `physical device` when it is. If it is missing, the container's user may not be allowed to open the device. Give it the group that owns it:

```bash
docker run --group-add "$(stat -c %g /dev/dri/renderD128)" --device /dev/dri ...
```

With rootless Podman use `--group-add keep-groups` instead. This was not needed on the machine it was tested on, so both are `INFERRED`. NVIDIA's own driver is not in the image and has not been tried.


</Accordion>

<Accordion title="Permission denied in /data">


A named volume, as above, just works. A folder of your own has to belong to user 1000: `sudo chown 1000:1000 the-folder`. With rootless Podman, add `--userns keep-id:uid=1000,gid=1000`.


</Accordion>

## What is broken

- **A disconnect is not a crash.** If Roblox kicks you, for example for being idle, or the server closes, Roblox stays open on its error message and the container keeps running. Restart it on a timer if that matters.
- **No sound and no plugins.** Nothing in the container plays sound, and the sandbox plugins run in is not available there (`INFERRED`).
- **No first-person mouse over VNC.** The hidden display cannot capture the pointer.

## Build it yourself

Put the `.deb` for your machine from the [releases page](https://github.com/luohoa97/cordial/releases) (newer than 0.37.3) in `packaging/container/`, then:

```bash
docker build -t cordial packaging/container
```

Never publish an image or a volume with Roblox's files in it. Why it works this way: [ADR-090](/adr/ADR-090-a-headless-container).
