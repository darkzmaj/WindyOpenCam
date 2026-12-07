# WindyOpenCam early alpha is out

**WindyOpenCam** locks your Windows PC when nobody is in front of it. Walk
away and the PC locks a few seconds later. Come back and Windows Hello Face
signs you in as usual.

It's a small, free, open-source (GPL-3.0) app for Windows 11:

- **Locks when you leave.** You set the delay (3 seconds by default).
- **Doesn't lock while you're there.** Looking away, down at your phone or
  up at another monitor doesn't count as leaving.
- **Unlocking stays with Windows.** WindyOpenCam never unlocks anything and
  never touches your password. Windows Hello does the sign-in.
- **Remote-friendly.** After you unlock remotely (e.g. TeamViewer) with
  nobody at the desk, it waits until someone is back.
- **Private by design.** Everything runs on your PC: no cloud, no telemetry,
  no recordings, no saved camera images.
- **One screen.** Turn auto-lock on, pick the delay, done.

**Requirements:** Windows 11 and a Windows Hello Face camera (IR camera, for
example Logitech BRIO), with Windows Hello Face set up.

## This is an early alpha

So far it has been tested on exactly one PC with one camera. It may lock you
at the wrong moment, or fail to lock. Please don't rely on it as your only
security. No promises on features or timelines yet. This release is about
finding out whether it's useful and what needs fixing.

**Testers wanted.** If you try it, please tell us:

- Did it lock when you left, and how quickly?
- Did it ever lock while you were still at the PC? What were you doing?
- Your camera model and lighting setup.
- Whether you'd actually keep using it.

Feedback goes through GitHub issues: there's a short form for bug reports and
another for general feedback.

## Also coming

- **Irso Browser** is in final testing, with last finishing touches and
  polish. Expect the desktop release in the coming weeks. After that, work
  moves on to the mobile version.
- **PulseGuard** (Minecraft plugin) is expected in the next week or two.
