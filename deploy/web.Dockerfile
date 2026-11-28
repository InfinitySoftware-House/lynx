# The viewer page in a container of its own: publishing it never restarts the relay.
FROM nginx:stable-alpine
COPY static/index.html /usr/share/nginx/html/index.html
