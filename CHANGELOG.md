# Changelog

## [0.7.1](https://github.com/Ferdinand99/Nimble-Newt/compare/v0.7.0...v0.7.1) (2026-12-29)


### Bug Fixes

* **deps:** update zbus to 5.19.1 ([#105](https://github.com/Ferdinand99/Nimble-Newt/issues/105)) ([2226c65](https://github.com/Ferdinand99/Nimble-Newt/commit/2226c650d80d52f756783d796ba54e06562a6dc7))

## [0.7.0](https://github.com/Ferdinand99/Nimble-Newt/compare/v0.6.0...v0.7.0) (2026-12-16)


### Features

* search open tabs and find workspace files ([#97](https://github.com/Ferdinand99/Nimble-Newt/issues/97)) ([2bd3449](https://github.com/Ferdinand99/Nimble-Newt/commit/2bd3449e4abc1dc08e8db0c49411df010eb9afef))

## [0.6.0](https://github.com/Ferdinand99/Nimble-Newt/compare/v0.5.0...v0.6.0) (2026-12-16)


### Features

* prepare verified Windows repair packages for Hedgerow ([#95](https://github.com/Ferdinand99/Nimble-Newt/issues/95)) ([d4ac142](https://github.com/Ferdinand99/Nimble-Newt/commit/d4ac142614fd8961db0efe07a5e103dd2d98c47d))

## [0.5.0](https://github.com/Ferdinand99/Nimble-Newt/compare/v0.4.1...v0.5.0) (2026-12-07)


### Features

* **compare:** compare a tab with its saved version ([#71](https://github.com/Ferdinand99/Nimble-Newt/issues/71)) ([73c5606](https://github.com/Ferdinand99/Nimble-Newt/commit/73c56069252356580e7b2453a6e855dceb519592))
* **editorconfig:** follow the project's .editorconfig ([#70](https://github.com/Ferdinand99/Nimble-Newt/issues/70)) ([5d0cae3](https://github.com/Ferdinand99/Nimble-Newt/commit/5d0cae3794e54372eb28eddc1d8ff8b395063b4d))
* **extensions:** browse and install from a signed catalogue ([#77](https://github.com/Ferdinand99/Nimble-Newt/issues/77)) ([a5712fc](https://github.com/Ferdinand99/Nimble-Newt/commit/a5712fccec627029a888165a44ba58a8a151913a))
* **extensions:** sandboxed panels that run no extension script ([#76](https://github.com/Ferdinand99/Nimble-Newt/issues/76)) ([0084b21](https://github.com/Ferdinand99/Nimble-Newt/commit/0084b21a08e206058e7fed16afa5524b84b86916))
* **extensions:** ship the real catalogue public key ([#80](https://github.com/Ferdinand99/Nimble-Newt/issues/80)) ([94ccb2b](https://github.com/Ferdinand99/Nimble-Newt/commit/94ccb2bc231f9aa2008fde1c996d1df8a34f8c32))
* **git:** show changes against HEAD in the gutter and the branch in the status bar ([#72](https://github.com/Ferdinand99/Nimble-Newt/issues/72)) ([8d3c15e](https://github.com/Ferdinand99/Nimble-Newt/commit/8d3c15e22fe506210a536e4370f1bc0ae7ca59ab))
* **large-files:** edit files above 256 MB without loading them ([#75](https://github.com/Ferdinand99/Nimble-Newt/issues/75)) ([e3f2d93](https://github.com/Ferdinand99/Nimble-Newt/commit/e3f2d93e99273bd08a52e61e07f05428e61f23f7))
* **spellcheck:** check spelling in prose, comments and strings ([#73](https://github.com/Ferdinand99/Nimble-Newt/issues/73)) ([ecfb485](https://github.com/Ferdinand99/Nimble-Newt/commit/ecfb485c39c9525c7ac37b8af287f25c15d1234a))
* **split:** show two different tabs side by side, both editable ([#74](https://github.com/Ferdinand99/Nimble-Newt/issues/74)) ([7a38d93](https://github.com/Ferdinand99/Nimble-Newt/commit/7a38d93ff98dfcda2138eaaca8e1c250934c796f))


### Bug Fixes

* 0.5 release review fixes ([#78](https://github.com/Ferdinand99/Nimble-Newt/issues/78)) ([1cbaafb](https://github.com/Ferdinand99/Nimble-Newt/commit/1cbaafb54193477bb0cdbb2c7a49dcca291d1c19))
* ask again after any change to dropped large-file edits; compare extension names without case ([#79](https://github.com/Ferdinand99/Nimble-Newt/issues/79)) ([6359069](https://github.com/Ferdinand99/Nimble-Newt/commit/635906943e123abcdc1ec41b2b4d707149ec560a))
* **deps:** update serde_json to 1.0.157 for RUSTSEC-2026-0649 ([#82](https://github.com/Ferdinand99/Nimble-Newt/issues/82)) ([629738e](https://github.com/Ferdinand99/Nimble-Newt/commit/629738ea5456efb0ff8b01cb694439fcc6113372))

## [0.4.1](https://github.com/Ferdinand99/Nimble-Newt/compare/v0.4.0...v0.4.1) (2026-12-06)


### Bug Fixes

* **extensions:** limit storage writes and refuse ui calls outside commands (NN-05) ([#65](https://github.com/Ferdinand99/Nimble-Newt/issues/65)) ([4e20657](https://github.com/Ferdinand99/Nimble-Newt/commit/4e20657242431e5052072e2ad1daf51a366bac5d))
* **security:** hash extension packages, restrict session files, drop test hooks from releases (NN-07) ([#66](https://github.com/Ferdinand99/Nimble-Newt/issues/66)) ([63d8f28](https://github.com/Ferdinand99/Nimble-Newt/commit/63d8f2806b038eeb9cf1be54c284de279a8046d5))
* **updater:** bind the update version to the signature (NN-06) ([#67](https://github.com/Ferdinand99/Nimble-Newt/issues/67)) ([65afff4](https://github.com/Ferdinand99/Nimble-Newt/commit/65afff41fa6b0b37cfab063ed2c38fb1324299e5))

## [0.4.0](https://github.com/Ferdinand99/Nimble-Newt/compare/v0.3.1...v0.4.0) (2026-11-20)


### Features

* **editor:** add Edit, Split and Read views for Markdown files ([#51](https://github.com/Ferdinand99/Nimble-Newt/issues/51)) ([528da33](https://github.com/Ferdinand99/Nimble-Newt/commit/528da3300a0b1eda9e3d18ded0ebe7c6815c0e44))

## [0.3.1](https://github.com/Ferdinand99/Nimble-Newt/compare/v0.3.0...v0.3.1) (2026-11-05)


### Bug Fixes

* security review backlog ([#32](https://github.com/Ferdinand99/Nimble-Newt/issues/32)) ([0a629d8](https://github.com/Ferdinand99/Nimble-Newt/commit/0a629d8d0c15fabedc30bd0b4b1338fa082eeb9c))

## [0.3.0](https://github.com/Ferdinand99/Nimble-Newt/compare/v0.2.2...v0.3.0) (2026-10-28)


### ⚠ BREAKING CHANGES

* extension code now runs in a Web Worker, so it has no `window` or `document`. Extensions that used them stop working. The nimble v1 API is unchanged, and setTimeout, Promise and JSON stay available.

### Bug Fixes

* run extensions in a worker so they have no way out (NN-02) ([#30](https://github.com/Ferdinand99/Nimble-Newt/issues/30)) ([cd2449d](https://github.com/Ferdinand99/Nimble-Newt/commit/cd2449defa511192bedfa907fb03b173d8d5ddc5))

## [0.2.2](https://github.com/Ferdinand99/Nimble-Newt/compare/v0.2.1...v0.2.2) (2026-10-27)


### Bug Fixes

* security hardening from the October review ([#27](https://github.com/Ferdinand99/Nimble-Newt/issues/27)) ([ca6f2e9](https://github.com/Ferdinand99/Nimble-Newt/commit/ca6f2e9086f1c69eb0bf4e89791d2f6ac7a580cd))

## [0.2.1](https://github.com/Ferdinand99/Nimble-Newt/compare/v0.2.0...v0.2.1) (2026-10-24)


### Bug Fixes

* **deps:** update tokio (RUSTSEC-2026-0384), Dependabot and a weekly audit ([645b07b](https://github.com/Ferdinand99/Nimble-Newt/commit/645b07b95b5dee1d24e335bfec9548ec44339bec))

## [0.2.0](https://github.com/Ferdinand99/Nimble-Newt/compare/v0.1.0...v0.2.0) (2026-10-21)


### Features

* 26 interface languages with right-to-left support ([80fec37](https://github.com/Ferdinand99/Nimble-Newt/commit/80fec374e3fd6624da90b86362031c966bd3bcb0))
* 35 legacy code pages, follow file and a viewer for multi-gigabyte files ([80fec37](https://github.com/Ferdinand99/Nimble-Newt/commit/80fec374e3fd6624da90b86362031c966bd3bcb0))
* about 100 syntax languages, user-defined languages, macros, bookmarks, highlights, column editing, line operations, word completion and function list ([80fec37](https://github.com/Ferdinand99/Nimble-Newt/commit/80fec374e3fd6624da90b86362031c966bd3bcb0))
* compare files and tabs, split view, minimap and folder workspace ([80fec37](https://github.com/Ferdinand99/Nimble-Newt/commit/80fec374e3fd6624da90b86362031c966bd3bcb0))
* sandboxed extensions with permissions and three built-in examples ([80fec37](https://github.com/Ferdinand99/Nimble-Newt/commit/80fec374e3fd6624da90b86362031c966bd3bcb0))
* tools panel (JSON/XML, encodings, checksums, timestamps, UUIDs) ([80fec37](https://github.com/Ferdinand99/Nimble-Newt/commit/80fec374e3fd6624da90b86362031c966bd3bcb0))


### Bug Fixes

* never lose characters silently when saving in a legacy encoding ([80fec37](https://github.com/Ferdinand99/Nimble-Newt/commit/80fec374e3fd6624da90b86362031c966bd3bcb0))
* show the changelog in the update dialog ([80fec37](https://github.com/Ferdinand99/Nimble-Newt/commit/80fec374e3fd6624da90b86362031c966bd3bcb0))

## 0.1.0 (2026-10-21)


### Features

* first version of Nimble Newt ([#1](https://github.com/Ferdinand99/Nimble-Newt/issues/1)) ([69a09d0](https://github.com/Ferdinand99/Nimble-Newt/commit/69a09d09bed63e154350040eeceba12a664e7248))


### Miscellaneous Chores

* release 0.1.0 ([ffb1723](https://github.com/Ferdinand99/Nimble-Newt/commit/ffb1723fed97450d18af9dfc2a502f3e851fbdda))
