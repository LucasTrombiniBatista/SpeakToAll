# Imagem estática do SpeakToAll — serve o site via nginx.
# Build (na raiz do repo):
#   docker build -t speaktoall-site .
# Run local:
#   docker run --rm -p 8080:80 speaktoall-site
# Produção (VPS):
#   docker run -d --restart unless-stopped -p 80:80 --name speaktoall speaktoall-site

FROM nginx:alpine

# Configuração do nginx (gzip, cache estático, fallback para index.html)
COPY site/deploy/nginx.conf /etc/nginx/conf.d/default.conf

# Conteúdo estático: site + assets + mídia
COPY site/ /usr/share/nginx/html/
COPY assets/ /usr/share/nginx/html/assets/
COPY docs/media/ /usr/share/nginx/html/docs/media/

# Remove arquivos que não precisam ir ao ar
RUN rm -f /usr/share/nginx/html/speaktoall.figcraft \
          /usr/share/nginx/html/README.md \
          /usr/share/nginx/html/variables.figcraft.json

EXPOSE 80

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s \
  CMD wget -qO- http://127.0.0.1/ >/dev/null 2>&1 || exit 1

# nginx já tem CMD próprio; nada mais necessário.
