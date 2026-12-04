# supercharge-bin (AUR)

Prebuilt Supercharge CLI package for Arch Linux. Arch users can install it with:

```bash
yay -S supercharge-bin
```

or `paru -S supercharge-bin`.

This directory is the source for the AUR package `supercharge-bin`. It installs the official Linux release binary into `/usr/bin/supercharge` and the Apache-2.0 license into `/usr/share/licenses/supercharge-bin/LICENSE`.

The binary itself can emit shell completion scripts, but those scripts are not shipped here because they currently name the wrong command. Completions can be added once that is fixed in a release.

Do not install a `/usr/bin/sc` symlink: that path is already used by the official Arch `sc` package.

## Updating

From this directory, after a GitHub Release is published:

```bash
./update-from-release.sh v1.4.73
```

CI in `supercharge-cli/supercharge-releases` runs the same bump on each published release and, once AUR access is configured, pushes to `ssh://aur@aur.archlinux.org/supercharge-bin.git`.

## First publish (manual)

1. Create an account at https://aur.archlinux.org/register.
2. Add the AUR deploy SSH public key to that account.
3. Create the empty AUR repository, then push this directory:

```bash
git clone ssh://aur@aur.archlinux.org/supercharge-bin.git
cp PKGBUILD .SRCINFO LICENSE /path/to/supercharge-bin/
cd /path/to/supercharge-bin
git add PKGBUILD .SRCINFO LICENSE
git commit -m "supercharge-bin 1.4.73"
git push
```

4. Add the matching private key as the `AUR_SSH_PRIVATE_KEY` Actions secret on `supercharge-cli/supercharge-releases` (and on `supercharge-cli/supercharge` for manual runs).
