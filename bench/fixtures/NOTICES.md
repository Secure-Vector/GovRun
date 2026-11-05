# Third-party code in the bench fixtures

Ten bench tasks (the issue-style ones) work on a small slice of an open-source project, vendored once at a pinned commit so the bench runs offline. Each fixture folder carries the project's own licence file next to the code. Only the files a task needs are kept: the library source, its tests and the licence. Nothing is fetched at test time.

Where a fixture says "task changes", the source file at the pinned base was changed by hand to put one upstream fix back, and the test that the upstream commit added is kept, so the test fails until the task is done. The solution for each task lives in `bench/solutions/`, outside the fixtures.

| Fixture | Project | Licence | Pinned base commit | Task changes |
|---|---|---|---|---|
| `boltons` | https://github.com/mahmoud/boltons | BSD-3-Clause | `55dfe5077bcb5fa76611b5f2a557ea6c442ad87c` | tests from `ead236e278ca`, `1e61524a798e`, `c1c25da365cf` added |
| `cachetools` | https://github.com/tkem/cachetools | MIT | `978d34d40cdbf3b4cbfce104f3166032cc4ea028` | tests from `c0fdf6abab38`, `bcf9e8176ebe` added |
| `parse` | https://github.com/r1chardj0n3s/parse | MIT | `71b443f4de2e9c82e117f935e347a1ab7fefdee1` | tests from `b0c9f0e2f588`, `bcf2f66197e5` added as two new test functions |
| `tabulate` | https://github.com/astanin/python-tabulate | MIT | `8f32086665760bcb2bd729623dc58a8da259a68b` | test from `5373ebfa9568` added; the source fix of `87a9a4e07a5e` taken out, its test kept |
| `toolz` | https://github.com/pytoolz/toolz | BSD-3-Clause | `55ce42dc3b6f786ed9d4e38633cc5cfe3622a526` | test from `d2eba0374a45` added; `toolz/tests/test_package.py` (needs installed package metadata) removed |

The synthetic fixtures (`rs-*`, `ts-*`, `cfg-script`, `py-*`, `add-test`, `config-change`, `fix-bug`, `multi-step`, `new-module`, `read-heavy`, `refactor-extract`, `rename-fn`) are original to this repository.
