# syntax=docker/dockerfile:1
# OpenLDAP для proof-harness: Debian slapd 2.6, без сторонних образов
# (osixia/openldap не обновляется с 2021, Bitnami перевёл образы в legacy).
# CI e2e-temporal собирает этот же Dockerfile. Конфигурация и сиды приходят из /harness при
# старте (entrypoint.sh), в образе только пакеты.
FROM debian@sha256:d7e12182ce18b85b93007c1dedf31f2d29e01ccf3182cc4017c709b6259bc132

COPY install.sh /usr/local/lib/harness-openldap/install.sh
# Всё, что пишет slapd и entrypoint, принадлежит openldap: контейнер работает
# без root. /run/slapd (ldapi-сокет) Debian создаёт через systemd, здесь — сами.
RUN sh /usr/local/lib/harness-openldap/install.sh \
  && mkdir -p /run/slapd /var/lib/harness-tls \
  && chown -R openldap:openldap /run/slapd /var/lib/harness-tls /var/lib/ldap /etc/ldap/slapd.d

USER openldap
EXPOSE 389 636
ENTRYPOINT ["/harness/openldap/entrypoint.sh"]
