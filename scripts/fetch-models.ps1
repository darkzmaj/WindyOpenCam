# SPDX-License-Identifier: GPL-3.0-only
# Copyright (C) 2026 WindyOpenCam contributors
#
# Downloads the two pretrained models from the official OpenCV Model Zoo and
# verifies their SHA-256. Models are not committed to git.
#   YuNet (MIT)        https://github.com/opencv/opencv_zoo/tree/main/models/face_detection_yunet
#   SFace (Apache-2.0) https://github.com/opencv/opencv_zoo/tree/main/models/face_recognition_sface
#   NanoDet-Plus (Apache-2.0) https://github.com/opencv/opencv_zoo/tree/main/models/object_detection_nanodet
#   PP-HumanSeg (Apache-2.0) https://github.com/opencv/opencv_zoo/tree/main/models/human_segmentation_pphumanseg
#   MediaPipe palm detection + hand pose (Apache-2.0), same repository

$ErrorActionPreference = "Stop"
$dir = Join-Path $PSScriptRoot "..\models"
New-Item -ItemType Directory -Force $dir | Out-Null
$models = @(
    @{ n = "face_detection_yunet_2023mar.onnx";   p = "models/face_detection_yunet";   h = "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4" },
    @{ n = "face_recognition_sface_2021dec.onnx"; p = "models/face_recognition_sface"; h = "0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79" },
    @{ n = "palm_detection_mediapipe_2023feb.onnx"; p = "models/palm_detection_mediapipe"; h = "78ff51c38496b7fc8b8ebdb6cc8c1abb02fa6c38427c6848254cdaba57fcce7c" },
    @{ n = "handpose_estimation_mediapipe_2023feb.onnx"; p = "models/handpose_estimation_mediapipe"; h = "db0898ae717b76b075d9bf563af315b29562e11f8df5027a1ef07b02bef6d81c" },
    @{ n = "object_detection_nanodet_2022nov.onnx"; p = "models/object_detection_nanodet"; h = "4b82da9944b88577175ee23a459dce2e26e6e4be573def65b1055dc2d9720186" },
    @{ n = "human_segmentation_pphumanseg_2023mar.onnx"; p = "models/human_segmentation_pphumanseg"; h = "552d8a984054e59b5d773d24b9b12022b22046ceb2bbc4c9aaeaceb36a9ddf24" }
)
foreach ($m in $models) {
    $out = Join-Path $dir $m.n
    if (-not (Test-Path $out)) {
        Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/opencv/opencv_zoo/raw/main/$($m.p)/$($m.n)" -OutFile $out
    }
    $h = (Get-FileHash -Algorithm SHA256 $out).Hash.ToLower()
    if ($h -ne $m.h) { Remove-Item $out; throw "SHA-256 mismatch for $($m.n)" }
    Write-Host "ok  $($m.n)"
}
