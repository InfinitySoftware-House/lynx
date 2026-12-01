# The public site in a container of its own: publishing it never restarts the relay.
#   /       presentation page (site/), /?room=NAME redirects to /watch?room=NAME
#   /watch  viewer page (static/index.html)
FROM nginx:stable-alpine
ARG APP_NAME=Lynx
COPY site /tmp/site
RUN sh /tmp/site/render.sh /usr/share/nginx/html "$APP_NAME" && rm -rf /tmp/site
COPY static/index.html /usr/share/nginx/html/watch.html
COPY deploy/nginx.conf /etc/nginx/conf.d/default.conf
