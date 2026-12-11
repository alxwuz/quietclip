# Third-party notices

QuietClip itself is licensed under the PolyForm Noncommercial License 1.0.0 (see `LICENSE.md`).
It includes or is built from the following third-party components, which keep their own licenses.

## NVIDIA Video Codec SDK header (`vendor/nvEncodeAPI.h`, translated into `src/encode/nvenc_sys.rs`)

```
Copyright (c) 2010-2024 NVIDIA Corporation

Permission is hereby granted, free of charge, to any person
obtaining a copy of this software and associated documentation
files (the "Software"), to deal in the Software without
restriction, including without limitation the rights to use,
copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the software, and to permit persons to whom the
software is furnished to do so, subject to the following
conditions:

The above copyright notice and this permission notice shall be
included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES
OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT
HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR
OTHER DEALINGS IN THE SOFTWARE.
```

## Rust crates

Used under the MIT license (each is dual-licensed MIT OR Apache-2.0 unless noted). Crates marked
(build) are compile-time code generators and are not present in the released executable.

| Crate | Version | License |
|---|---|---|
| equivalent | 1.0.3 | Apache-2.0 OR MIT |
| hashbrown | 0.17.2 | MIT OR Apache-2.0 |
| indexmap | 2.14.2 | Apache-2.0 OR MIT |
| proc-macro2 (build) | 1.0.107 | MIT OR Apache-2.0 |
| quote (build) | 1.0.47 | MIT OR Apache-2.0 |
| serde | 1.0.230 | MIT OR Apache-2.0 |
| serde_core | 1.0.230 | MIT OR Apache-2.0 |
| serde_derive (build) | 1.0.230 | MIT OR Apache-2.0 |
| serde_spanned | 1.1.3 | MIT OR Apache-2.0 |
| syn (build) | 3.0.10, 2.0.119 | MIT OR Apache-2.0 |
| toml | 1.2.3 | MIT OR Apache-2.0 |
| toml_datetime | 1.1.3 | MIT OR Apache-2.0 |
| toml_parser | 1.1.7 | MIT OR Apache-2.0 |
| toml_writer | 1.2.0 | MIT OR Apache-2.0 |
| unicode-ident (build) | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| windows, windows-core, windows-collections, windows-future, windows-link, windows-numerics, windows-reference, windows-result, windows-strings, windows-threading, windows-time | 0.101.0 | MIT OR Apache-2.0 |
| windows-implement, windows-interface (build) | 0.101.0 | MIT OR Apache-2.0 |
| winnow | 1.0.5 | MIT |

### MIT License (applies to the crates above as chosen)

```
Permission is hereby granted, free of charge, to any person obtaining a copy of
this software and associated documentation files (the "Software"), to deal in
the Software without restriction, including without limitation the rights to
use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software is furnished to do so,
subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS
FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER
IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```

Copyright for each crate belongs to its respective authors, as listed in the crate's repository
(windows-rs: Microsoft Corporation; serde: Erick Tryzelaar and David Tolnay; toml, toml_*:
the toml-rs contributors; winnow: the winnow contributors; indexmap, hashbrown, equivalent:
their contributors).
