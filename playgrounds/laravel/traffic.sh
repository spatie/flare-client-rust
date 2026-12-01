#!/usr/bin/env bash
# Sends a mix of requests to the playground server, like the visitors of a shop.
#
# Usage: playgrounds/laravel/traffic.sh [rounds] [url]
#
# Start the server and the queue worker first, so the jobs of the checkouts run:
#
#   cargo run -p laravel-playground -- serve
#   cargo run -p laravel-playground -- queue:work

set -euo pipefail

rounds="${1:-10}"
url="${2:-http://127.0.0.1:8000}"
terms=(desk lamp chair shelf mug oak walnut steel)
errors=(/error /panic /report /api/query-error)

# Sends one request, and prints the status, the time and the path.
request() {
  local method="$1" path="$2" body="${3:-}"
  local args=(--silent --output /dev/null --request "$method"
    --write-out "%{http_code} %{time_total}s ${method} ${path}\n")
  if [[ -n "$body" ]]; then
    args+=(--header "Content-Type: application/json" --data "$body")
  fi

  curl "${args[@]}" "${url}${path}" || echo "failed ${method} ${path}"
}

# Prints the body of a checkout with one to three random products.
cart() {
  local customer=$((RANDOM % 24 + 1)) count=$((RANDOM % 3 + 1)) items=""
  for ((i = 0; i < count; i++)); do
    items+="${items:+,}{\"product\":$((RANDOM % 30 + 1)),\"quantity\":$((RANDOM % 3 + 1))}"
  done

  printf '{"customer":%d,"items":[%s]}' "$customer" "$items"
}

for ((round = 1; round <= rounds; round++)); do
  echo "round ${round} of ${rounds}"
  request GET /
  request GET /api/shop/dashboard
  request GET /api/shop/products
  request GET "/api/shop/search/${terms[RANDOM % ${#terms[@]}]}"
  # Some ids are above the 120 orders of the seed data, so a few requests are 404s.
  request GET "/api/shop/orders/$((RANDOM % 130 + 1))"
  request GET "/api/shop/customers/$((RANDOM % 24 + 1))/history"
  request POST /api/shop/checkout "$(cart)"
  request POST /api/shop/checkout "$(cart)"
  request GET /api/users
  request GET /log
  request GET /api/queue/job

  # About one round in four has the slow report and a job chain, and one round in
  # five an error.
  if ((RANDOM % 4 == 0)); then
    request GET /api/shop/reports/sales
    request GET /api/queue/chain
  fi
  if ((RANDOM % 5 == 0)); then
    request GET "${errors[RANDOM % ${#errors[@]}]}"
  fi
done
