# Contributing

Thanks for helping improve MiRef. Please follow the [code of conduct](CODE_OF_CONDUCT.md).

## Bugs and ideas

- Use the [bug report](https://github.com/waynedevvn/MiRef/issues/new/choose) form for reproducible problems. Include your app version, operating system, steps, expected and actual results, and screenshots or a small sample board if helpful. Remove private content first.
- Start a [Discussion](https://github.com/waynedevvn/MiRef/discussions) before requesting a feature so the community can discuss the problem and possible solutions.
- Report security vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## Development

See the [development guide](docs/development.md) for setup, build commands and tests. Keep changes focused and explain the user-facing behavior in your pull request.

## Contributor license agreement

MiRef is licensed under the [PolyForm Noncommercial License 1.0.0](LICENSE) or the
[PolyForm Internal Use License 1.0.0](LICENSE-INTERNAL-USE), at the user's choice, and is also offered under paid commercial
licenses (request one at https://miref.e18.us/licence). So that both stay possible, every contribution needs this
agreement. By opening a pull request you agree that:

1. You wrote the contribution, or you have the right to submit it, and it contains no code copied from projects whose
   licenses do not allow this.
2. You keep the copyright in your contribution, and you grant Wayne (the MiRef maintainer) a perpetual, worldwide,
   non-exclusive, royalty-free, irrevocable license to use, copy, modify, distribute and sublicense it, under the
   PolyForm Noncommercial and PolyForm Internal Use licenses, under commercial licenses, or under any other terms.
3. You grant the same parties a patent license for any of your patents that the contribution necessarily infringes.
4. Your contribution is given as is, without warranty.

Sign every commit with `git commit -s` (`Signed-off-by: Your Name <you@example.com>` with your real name) to confirm
this agreement. Pull requests with unsigned commits are not merged.

## Pull request checklist

- [ ] Describe the change and link the relevant issue or discussion.
- [ ] Every commit is signed off (`git commit -s`) and I agree to the contributor license agreement above.
- [ ] Run the tests for each crate you changed and report the results.
- [ ] If you changed user-facing strings, run `python3 scripts/i18n_missing.py` and review the output.
- [ ] Do not add new top-level `tests/*.rs` files; put unit tests alongside the code or use the existing integration test structure.
- [ ] Update documentation when behavior or setup changes.
