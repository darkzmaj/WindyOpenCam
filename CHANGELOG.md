# Changelog

## Unreleased

- Locking now uses a person detector (NanoDet-Plus, COCO person class, ~4 MB
  model) when no face is visible. It locks only when nobody at all is in view.
  Bending over, turning around or looking down no longer counts as leaving.
  This replaces the image-change check, which caused both missed locks and
  false locks.
- Chair rule: it locks when you leave the chair, even if you are still in the
  camera's view (for example standing beside the desk). The chair position is
  learned from where your face is while you sit. Leaving is either your face
  going up out of the picture (standing up), or nobody at the chair: no human
  pixels in the chair strip (PP-HumanSeg segmentation, ~6 MB model) and no
  strong person detection covering the chair position.

## 0.1.0-alpha.1 (2026-12-07)

First public early alpha.

- One-screen app: auto-lock on/off and "lock after N seconds" (2 s to 10 min,
  default 3 s). Status of the camera, Windows Hello Face and the service.
- Locks only when nobody is in view and the seat area has clearly changed.
  Looking away, down or up doesn't lock. No calibration or enrollment needed.
- After a remote unlock with nobody at the desk, no lock until someone is seen.
- Unlocking is left to Windows (Windows Hello Face, PIN, password).
- Background service restarts itself if the camera stalls.
- Camera-with-padlock icon on the exe, the window and the Start Menu shortcut.
- Removed from the app: 2FA, face enrollment, calibration, thumbs-up
  authorization. The code for these remains, but it is off and untested in
  this mode.
