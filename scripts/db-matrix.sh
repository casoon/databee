#!/usr/bin/env bash
# Runs the integration tests against several database servers in Docker.
# Usage: scripts/db-matrix.sh [target ...]
#   targets: a PostgreSQL major version (15 16 17 18 19), mysql:8.4, mysql:9, mariadb:10.11,
#   mariadb:11.4, mongo:7.0, mongo:8.0 or mssql:2022 (SQL Server, linux/amd64 image, Developer
#   edition); the aliases `postgres` (15..19), `mysql`, `mariadb`, `mongodb` (both versions of each),
#   `mssql` (= mssql:2022) and `all`. Default: all.
# DB_MATRIX_CARGO_ARGS narrows the run, e.g. "-p databee-mysql --all-features" (default:
# --workspace --all-features). PG_MATRIX_CARGO_ARGS is read as a fallback.
# Each run sets only the variable of its server: DATABEE_TEST_PG_URL for PostgreSQL,
# DATABEE_TEST_MYSQL_URL for MySQL, DATABEE_TEST_MARIADB_URL for MariaDB,
# DATABEE_TEST_MONGODB_URL for MongoDB, DATABEE_TEST_MSSQL_URL for SQL Server (the `sa` password in
# the script is a test value of the throw-away container); the tests of the other servers skip. SQLite needs no server and runs with every target.
# Cross-database tests (MySQL/MariaDB/MongoDB/SQL Server to PostgreSQL) also need a PostgreSQL server: set
# DATABEE_TEST_CROSS_PG_URL (not touched by the matrix) to run them in the MySQL/MariaDB/MongoDB/SQL Server runs.
set -uo pipefail
cd "$(dirname "$0")/.."

targets=()
for arg in "$@"; do
  case "$arg" in
    all) targets+=(15 16 17 18 19 mysql:8.4 mysql:9 mariadb:10.11 mariadb:11.4 mongo:7.0 mongo:8.0 mssql:2022) ;;
    postgres) targets+=(15 16 17 18 19) ;;
    mysql) targets+=(mysql:8.4 mysql:9) ;;
    mariadb) targets+=(mariadb:10.11 mariadb:11.4) ;;
    mongodb) targets+=(mongo:7.0 mongo:8.0) ;;
    mssql) targets+=(mssql:2022) ;;
    *) targets+=("$arg") ;;
  esac
done
[ ${#targets[@]} -eq 0 ] && targets=(15 16 17 18 19 mysql:8.4 mysql:9 mariadb:10.11 mariadb:11.4 mongo:7.0 mongo:8.0 mssql:2022)

if ! command -v docker >/dev/null || ! docker info >/dev/null 2>&1; then
  echo "error: docker is not available; run the tests against local servers instead:" >&2
  echo "  DATABEE_TEST_PG_URL=postgres://user@localhost:5432/postgres cargo test --workspace --all-features" >&2
  echo "  DATABEE_TEST_MYSQL_URL=mysql://root@localhost:3306 cargo test --workspace --all-features" >&2
  echo "  DATABEE_TEST_MONGODB_URL=mongodb://localhost:27017 cargo test --workspace --all-features" >&2
  echo "  DATABEE_TEST_MSSQL_URL='mssql://sa:...@localhost:1433?trust_server_certificate=true' cargo test --workspace --all-features" >&2
  exit 2
fi

# The `sa` password of the throw-away SQL Server container; only a test value.
MSSQL_TEST_PASSWORD=Databee_Test_1

cargo_args=${DB_MATRIX_CARGO_ARGS:-${PG_MATRIX_CARGO_ARGS:---workspace --all-features}}

# Containers go with their anonymous volumes (`-v`): the database images declare a data
# volume, and without it every run would leave a few hundred MB in the VM.
containers=()
cleanup() {
  for c in "${containers[@]:-}"; do
    [ -n "$c" ] && docker rm -fv "$c" >/dev/null 2>&1
  done
}
trap cleanup EXIT INT TERM

status=0
results=()
for t in "${targets[@]}"; do
  case "$t" in
    [0-9]*)
      kind=postgres; image="postgres:$t"; port=$((54300 + t)); inner=5432
      env_args=(-e POSTGRES_HOST_AUTH_METHOD=trust)
      ;;
    mysql:*)
      kind=mysql; image="$t"; v=${t#mysql:}; port=$((34300 + ${v//./})); inner=3306
      env_args=(-e MYSQL_ALLOW_EMPTY_PASSWORD=1)
      ;;
    mariadb:*)
      kind=mariadb; image="$t"; v=${t#mariadb:}; port=$((34300 + ${v//./})); inner=3306
      env_args=(-e MARIADB_ALLOW_EMPTY_ROOT_PASSWORD=1)
      ;;
    mongo:*)
      kind=mongodb; image="$t"; v=${t#mongo:}; port=$((37000 + ${v//./})); inner=27017
      env_args=()
      ;;
    mssql:*)
      kind=mssql; v=${t#mssql:}; image="mcr.microsoft.com/mssql/server:$v-latest"; port=$((41000 + v)); inner=1433
      env_args=(-e ACCEPT_EULA=Y -e MSSQL_PID=Developer -e "MSSQL_SA_PASSWORD=$MSSQL_TEST_PASSWORD" --platform linux/amd64)
      ;;
    *)
      echo "error: unknown target $t" >&2; results+=("$t: unknown target"); status=1; continue ;;
  esac
  name="databee-db-${t//[:.]/-}"
  containers+=("$name")
  docker rm -fv "$name" >/dev/null 2>&1
  echo "== $image on port $port"
  if ! docker run -d --name "$name" -p "$port:$inner" ${env_args[@]+"${env_args[@]}"} "$image" >/dev/null; then
    results+=("$t: FAILED to start"); status=1; continue
  fi
  ready=0
  for _ in $(seq 1 90); do
    # TCP check: the init-time server only listens on the socket.
    case "$kind" in
      postgres) docker exec "$name" pg_isready -h 127.0.0.1 -U postgres >/dev/null 2>&1 && ready=1 ;;
      mssql) docker exec "$name" /opt/mssql-tools18/bin/sqlcmd -C -S localhost -U sa -P "$MSSQL_TEST_PASSWORD" -Q "SELECT 1" >/dev/null 2>&1 && ready=1 ;;
      mongodb) docker exec "$name" mongosh --quiet --host 127.0.0.1 --eval 'db.adminCommand({ping: 1}).ok' >/dev/null 2>&1 && ready=1 ;;
      *) docker exec "$name" sh -c 'mariadb -h127.0.0.1 -uroot -e "select 1" || mysql -h127.0.0.1 -uroot -e "select 1"' >/dev/null 2>&1 && ready=1 ;;
    esac
    [ "$ready" -eq 1 ] && break
    sleep 1
  done
  # The host reaches the server through the VM's port forwarding, which can accept connections
  # before the server behind it answers; require three successful host-side checks in a row.
  if [ "$ready" -eq 1 ] && [ "$kind" = postgres ] && command -v pg_isready >/dev/null; then
    ready=0; streak=0
    for _ in $(seq 1 60); do
      if pg_isready -q -h 127.0.0.1 -p "$port" -U postgres; then streak=$((streak + 1)); else streak=0; fi
      [ "$streak" -ge 3 ] && { ready=1; break; }
      sleep 1
    done
  fi
  # MongoDB: the same through the forwarded port, with one OP_MSG `hello` over a plain socket.
  if [ "$ready" -eq 1 ] && [ "$kind" = mongodb ] && command -v python3 >/dev/null; then
    ready=0; streak=0
    for _ in $(seq 1 60); do
      if python3 - "$port" <<'PY' 2>/dev/null
import socket, struct, sys
e = b"\x10hello\x00" + struct.pack("<i", 1) + b"\x02$db\x00" + struct.pack("<i", 6) + b"admin\x00"
body = struct.pack("<I", 0) + b"\x00" + struct.pack("<i", len(e) + 5) + e + b"\x00"
msg = struct.pack("<iiii", 16 + len(body), 1, 0, 2013) + body
s = socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=3)
s.sendall(msg)
sys.exit(0 if b"isWritablePrimary" in s.recv(4096) else 1)
PY
      then streak=$((streak + 1)); else streak=0; fi
      [ "$streak" -ge 3 ] && { ready=1; break; }
      sleep 1
    done
  fi
  # SQL Server: the same, with one TDS prelogin packet over a plain socket; the answer is a
  # packet of type 4.
  if [ "$ready" -eq 1 ] && [ "$kind" = mssql ] && command -v python3 >/dev/null; then
    ready=0; streak=0
    for _ in $(seq 1 60); do
      if python3 - "$port" <<'PY' 2>/dev/null
import socket, struct, sys
payload = b"\x00\x00\x0b\x00\x06" + b"\x01\x00\x11\x00\x01" + b"\xff" + b"\x10\x00\x00\x00\x00\x00" + b"\x00"
packet = struct.pack(">BBHHBB", 0x12, 0x01, 8 + len(payload), 0, 1, 0) + payload
s = socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=3)
s.sendall(packet)
sys.exit(0 if s.recv(4096)[:1] == b"\x04" else 1)
PY
      then streak=$((streak + 1)); else streak=0; fi
      [ "$streak" -ge 3 ] && { ready=1; break; }
      sleep 1
    done
  fi
  if [ "$ready" -ne 1 ]; then
    results+=("$t: FAILED (server not ready)"); status=1; docker rm -fv "$name" >/dev/null 2>&1; continue
  fi
  case "$kind" in
    postgres) url_env="DATABEE_TEST_PG_URL=postgres://postgres@localhost:$port/postgres" ;;
    mysql) url_env="DATABEE_TEST_MYSQL_URL=mysql://root@127.0.0.1:$port" ;;
    mariadb) url_env="DATABEE_TEST_MARIADB_URL=mariadb://root@127.0.0.1:$port" ;;
    mongodb) url_env="DATABEE_TEST_MONGODB_URL=mongodb://127.0.0.1:$port" ;;
    mssql) url_env="DATABEE_TEST_MSSQL_URL=mssql://sa:$MSSQL_TEST_PASSWORD@127.0.0.1:$port?trust_server_certificate=true" ;;
  esac
  # shellcheck disable=SC2086
  # The cross-database PostgreSQL server only goes to the MySQL/MariaDB/MongoDB/SQL Server runs.
  cross_env="DATABEE_TEST_CROSS_PG_URL="
  case "$kind" in mysql|mariadb|mongodb|mssql) cross_env="DATABEE_TEST_CROSS_PG_URL=${DATABEE_TEST_CROSS_PG_URL:-}" ;; esac
  if env -u DATABEE_TEST_PG_URL -u DATABEE_TEST_MYSQL_URL -u DATABEE_TEST_MARIADB_URL -u DATABEE_TEST_MONGODB_URL -u DATABEE_TEST_MSSQL_URL \
      "$cross_env" "$url_env" cargo test $cargo_args; then
    results+=("$t: ok")
  else
    results+=("$t: FAILED"); status=1
  fi
  docker rm -fv "$name" >/dev/null 2>&1
done

echo
echo "== summary"
printf '%s\n' "${results[@]}"
exit $status
