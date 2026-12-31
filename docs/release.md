# Release

A `v*` tag runs `.github/workflows/release.yml`: tests, then the daemon, the AppImage and the APK, into a **draft** GitHub release. Nothing is public until the draft is published by hand.

## Once

- Create the Android key with `keytool -genkeypair -keystore goggins.jks -alias upload -keyalg RSA -keysize 4096 -validity 10000`. Keep it and its password outside the repository, with a backup: an APK signed with another key cannot update an installed one.
- Add the repository secrets `ANDROID_KEYSTORE` (the file in base64) and `ANDROID_KEYSTORE_PASSWORD`.
- To sign on this computer, write `app/src-tauri/gen/android/keystore.properties` (ignored by git) with `storeFile`, `password` and `keyAlias`.
- A debug build has another signature: uninstall it before the first release APK.

## Each version

1. Set the same version in `Cargo.toml`, `app/src-tauri/Cargo.toml`, `app/src-tauri/tauri.conf.json` and both lock files. The workflow refuses a tag that differs.
2. Tag, push the tag, try the draft's files, publish.

## Not covered

- App stores: releases are on GitHub only.
- iOS, macOS and Windows: no build exists, and the daemon needs Linux with systemd.
- Third-party licence notices are not gathered in the packages yet.
