FROM python:3.13-slim-bookworm
WORKDIR /app
COPY requirements.txt .
RUN pip install --no-cache-dir -r requirements.txt
COPY --chown=10001:10001 request_help ./request_help
ENV PYTHONDONTWRITEBYTECODE=1 BIND_HOST=0.0.0.0 PORT=8080
USER 10001:10001
ENTRYPOINT ["python", "-m", "request_help"]
