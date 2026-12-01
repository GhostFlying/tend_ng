# Rust job time budget on Main CI

Run 46645827267 reached the 20-minute Rust job deadline before packaging commit 23afed41. The previous production commit took 19 minutes 12 seconds on this job. The new ordinary Attention scenario passed in 1 minute 46 seconds.

Raise the Rust job deadline to 30 minutes to accommodate the measured runtime with headroom. Keep every existing step, test, dependency and artifact check. Verify the workflow diff locally, then check the actual Main CI result and SHA-specific published artifact.
