# Publicar uma versão

Revise a diferença desde a última tag: exclua material pessoal e confirme benefícios e limites com hardware real. Atualize `Cargo.toml`, `Cargo.lock`, `CHANGELOG.md`, `docs/releases/vX.Y.Z.md` e o card da versão. Com o commit em `main`, rode `./release vX.Y.Z` e confira `gh release view vX.Y.Z` depois da publicação.

Falha de infraestrutura: `gh run rerun ID --failed`. Correção no código: use uma versão nova, não mova a tag publicada.

Depois da publicação, atualize `packaging/aur/ramdog-bin`: versão, `pkgrel=1` e checksums dos dois tarballs e do ícone. Gere `.SRCINFO` com `makepkg --printsrcinfo > .SRCINFO`, confira com `makepkg -f` e versione os dois arquivos. Confira também a imagem em Settings → Social preview (`docs/media/banners/og-en.png`).
