# Testing WindyOpenCam (early alpha)

Thanks for trying it! This is an early alpha: it may misbehave, and nothing is
promised yet. What helps most is knowing **whether it's useful to you** and
**when it gets it wrong**.

## Before you start

- Know your Windows PIN or password. Windows sign-in always works, even if
  WindyOpenCam misbehaves.
- Set up Windows Hello Face first (Settings > Accounts > Sign-in options) if
  your camera supports it. The app shows whether it's set up.
- Install as described in the [README](../README.md#install), open the app,
  turn auto-lock on and press **Save**.

## 10-minute test

Use the default 3 s delay. After each step, note whether the result was right:

| # | Do this | Expected |
|---|---------|----------|
| 1 | Sit normally for 2 minutes | No lock |
| 2 | Look down at your phone for 30 s | No lock |
| 3 | Look left, right and up at another screen, 30 s each | No lock |
| 4 | Lean back and stretch, eat or drink | No lock |
| 5 | Stand up and walk out of view | Locks within about 3-5 s |
| 6 | Come back | Windows Hello unlocks you (or PIN/password) |
| 7 | Optional: unlock remotely (TeamViewer, RDP) with nobody at the desk | Stays unlocked until someone sits down and leaves again |

Then just use it normally for a day or two. Wrong locks in everyday use are
the most valuable reports.

## Sending feedback

- Something went wrong: open a **Bug report** issue.
- Anything else (useful or not, what's missing): open a **Feedback** issue.

Logs help with bug reports. Run, as administrator:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\collect-logs.ps1
```

This copies the last part of the service log to your Desktop. It contains
timestamps, states and numbers such as `faces=1 seat_change=0.12`, plus error
messages that can include file paths. No images. Look through it before sharing, and paste the lines from
around the time of the problem.

## Turning it off

- Untick auto-lock in the app and press Save, **or**
- pause it completely: `scripts\pause.ps1` (undo with `-Resume`), **or**
- uninstall: `scripts\uninstall.ps1`.
