---
title: "ADR-084: The launcher's logo is drawn in 3D with the player's character"
---
**Status:** accepted, 2026-12-22

## Context

On Frostbite days a sleigh carries Roblox's flat picture of the player (ADR-083,
decision 12). That picture has one pose and one side. For the everyday logo the
character was to come in, sit down and move, which needs its 3D model.

Roblox gives the address of that model, `thumbnails.roblox.com/v1/users/avatar-3d`,
only to somebody signed in.

## Decision

1. **The launcher draws it itself, with OpenGL**, in a `GtkGLArea` over the flat
   logo (`cordial_shell::character`). No 3D library: GTK already brings the
   functions, and it is one logo and one character. Nothing of Roblox's is
   shipped. The model is fetched for the player it belongs to.
2. **The saved login goes to that one address and nowhere else**, does not follow
   a redirect, and is not logged. The files themselves are public and are fetched
   without it, from `rbxcdn.com` only.
3. **It is asked for as seldom as possible.** The model is kept in the cache
   folder, `character/<profile>/avatar`. At each start the launcher asks for
   Roblox's public picture of the player, without the account, and only a changed
   one leads to a signed-in request. A round of those is up to four requests, 2, 4
   and 8 seconds apart, because Roblox draws a changed character when somebody
   asks. **The next round starts ten minutes after the last one at the earliest**,
   over restarts and after a failure too: the time is the date of a file beside
   the copy, and where that file cannot be written nothing is asked.
4. **An old copy is better than none**, so it is shown when Roblox does not
   answer. Another account on the same profile never gets it. Deleting the profile
   deletes it.
5. **A profile that requires a VPN asks nothing until its check passes**
   (ADR-016), and then has no character either.
6. **It must not cost anything where it would be slow.** The first twelve frames
   are timed before anything is seen, on top of the same flat logo. If the middle
   one of the last ten takes more than 12 ms, the logo stays flat and the driver's
   name goes into `slow-3d-drivers` in the cache folder, where the next start finds
   it. Cordial's version is written with it, so every update tries again: the name
   OpenGL gives has no Mesa version in it. A driver that draws on the processor is
   not tried at all. The driver is looked at before the character is asked for, so
   the login is not sent for a logo that stays flat. Afterwards one frame is timed every half second, and six in a
   row over 25 ms bring the flat logo back until Cordial starts again. That is not
   written down: a larger window or another program can cause it. Before either
   gives up, the character's light is worked out once a pixel instead of for each
   of the four samples, and it is timed anew.
7. **It stands still when nobody looks**: behind a running game, and while the bar
   is open. Afterwards it goes on where it stopped. Once the character sits, it is
   drawn about 30 times a second.
8. **It stays flat** in power saver mode, when the desktop's animations are off,
   and when nobody is signed in. Any error does the same, with one line in the
   debug log. Until 2026-12-23 it was flat right to left and in small windows too,
   because the logo was cut off there. It is whole at every size now (ADR-081,
   decision 7), and a window too low for it has no logo at all.
9. **One switch turns it off**, `logo_3d`, on by default. It acts when Settings
   closes, and off means that nothing is asked of Roblox for it either.
10. **A driver that crashes is given up after two starts in a row.** While the
    driver is looked at and the first twelve frames are drawn, a line with
    Cordial's version stands in `unfinished-3d-starts` in the cache folder. A
    crash leaves it there. Two of them, and the logo stays flat until Cordial is
    updated, without OpenGL being started for it. Not one, because somebody may
    have stopped the launcher just then. Twelve good frames delete the file. A
    crash later than that is not noticed. The views of decisions 12 and 13 have
    files of their own, `unfinished-3d-sleigh-starts` and
    `unfinished-3d-standing-starts`, because the logo's good frames come first,
    and two crashes in any of the three keep all of them flat.
11. **On Frostbite days it is drawn too, in Frostbite's colours and with the sleigh
    on it** (2026-12-23). Before, those days always had the flat logo, so the switch
    was on and did nothing. The sleigh is where the character would sit, so nobody
    sits on the logo, and that is solid with nobody signed in too. The rest of
    decision 8 still applies, and the flat logo has the sleigh as well.
12. **The character rides in the sleigh in 3D**, in a second view between the
    sleigh's two pictures, with the camera those were rendered with
    (`character::riding`). It is the same model, asked for with the login under
    decisions 2 to 5, and with the switch off it is not asked for. Without it the
    sleigh has Roblox's flat picture (ADR-083, decision 12). It is empty until
    either is there, and with nobody signed in: Santa, who used to stand in, was not
    wanted. It is timed like the logo.
13. **In the launcher's other layouts the character stands and waves** (2026-12-23;
    ADR-081, decision 8), in a third view with a camera and a shadow of its own
    (`character::standing`). Those layouts have only a small logo, which is drawn
    flat. It is the same model under decisions 2 to 5, timed like the logo, and its
    file is `unfinished-3d-standing-starts`. Where it cannot be drawn, or with the
    switch off, Roblox's public picture of the player is there instead, asked for
    without the account. So decision 9's "nothing is asked" is true of the shelf only.
14. **On Frostbite days it snows** (2026-12-24). The snow on the logo is a picture
    rendered beforehand with the logo's own camera (`tools/sleigh/snow.py`), so it is
    on the flat logo too, and costs no second pass of the solid. What falls is GTK's to
    draw (`snow.rs`), 30 times a second, under everything that is read or clicked. It
    is under decision 8's rules for what moves, but not the **3D logo** switch, because
    it needs no 3D: no game running, no power saver, animations on. The snow on the
    shelf gets deeper with time and is not kept for the next start.

## Evidence

Measured on 2026-12-22 with a Ryzen 5 7600 and a Radeon RX 6800 XT, in a hidden
sway at 60 Hz and 1024x800, over 20 seconds each: 5.8% of one core with the
character moving, 0.35% with the bar open and 1.0% with the switch off, most of
the last for the turning cards the page had then. In a test with the drawing left
out and the clock kept it was 1.25%, so the rest is the frames. One frame took 0.4
to 1.1 ms. With llvmpipe one takes 32 to 74 ms, and the logo stayed flat. The
character in the sleigh takes 0.3 ms a frame on the same card (2026-12-23).

On 2026-12-23, same machine, with light for each sample of the character: 0.3 to
0.5 ms a frame in the loop, where it was 0.3 to 0.4, and 25 ms of the graphics
card's time a second, where it was 22. The processor's time did not change: of about
1.3 ms a frame, 0.03 are this renderer's and the rest GTK's. Which of GTK's
renderers draws the window decides how much that is (ADR-047).

Standing still after the entrance except for a box around the character was
considered and left: the sheen moves over about 40% of the logo, by up to 20 of 255
steps, and would stop.

Not measured: a graphics card between those two. That 12 ms is the right limit is
a guess.
