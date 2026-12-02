# Deploy do site SpeakToAll (Docker)

Imagem estática (nginx:alpine) que serve `index.html` + assets + mídia. Tudo incluso — não precisa de Node, build ou runtime no servidor.

## Arquivos

- `Dockerfile` (raiz do repo) — build da imagem
- `site/deploy/nginx.conf` — config do nginx (gzip, cache estático)
- `site/deploy/docker-compose.yml` — opcional, para `docker compose up`
- `site/deploy/speaktoall-site.tar` — **imagem pronta** exportada (`docker save`), ~33 MB

## Opção A — Usar a imagem pronta (recomendado)

1. Copie o `.tar` para a VPS:
   ```bash
   scp site/deploy/speaktoall-site.tar usuario@VPS:/tmp/
   ```
2. Na VPS, carregue e rode:
   ```bash
   docker load -i /tmp/speaktoall-site.tar
   docker run -d --restart unless-stopped --name speaktoall -p 80:80 speaktoall-site
   ```
3. Abra `http://SEU_IP/` — pronto.

## Opção B — Buildar na VPS

Copie o repositório (ou só `site/`, `assets/`, `docs/media/` e o `Dockerfile`) e:
```bash
docker build -t speaktoall-site .
docker run -d --restart unless-stopped --name speaktoall -p 80:80 speaktoall-site
```

## Opção C — Registry (Docker Hub)

```bash
# na sua máquina
docker tag speaktoall-site SEU_USUARIO/speaktoall-site:latest
docker push SEU_USUARIO/speaktoall-site:latest
# na VPS
docker pull SEU_USUARIO/speaktoall-site:latest
docker run -d --restart unless-stopped --name speaktoall -p 80:80 SEU_USUARIO/speaktoall-site:latest
```

## Atualizar depois

Refaça o build, salve o tar de novo e repita os passos:
```bash
docker build -t speaktoall-site .
docker rm -f speaktoall
docker save -o site/deploy/speaktoall-site.tar speaktoall-site
# ... scp + load + run na VPS
```

## Notas

- A imagem roda na porta **80** interna; mapeie para a porta que quiser (`-p 8080:80`).
- Healthcheck incluso (`wget` no `/`).
- Para HTTPS na VPS, coloque um reverse proxy (Caddy/Traefik/nginx) na frente, ou use a porta `443` com certificado.
