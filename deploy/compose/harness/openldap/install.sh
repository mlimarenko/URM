#!/bin/sh
# Пакеты OpenLDAP-стенда. Один файл для Dockerfile (compose) и для джобы CI,
# которая ставит то же самое в тот же базовый образ debian по digest.
set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends \
  slapd ldap-utils python3 openssl ca-certificates
rm -rf /var/lib/apt/lists/*
