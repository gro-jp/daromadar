CREATE ROLE daromadar_owner LOGIN PASSWORD 'o';
CREATE ROLE daromadar_app   LOGIN PASSWORD 'a';
CREATE DATABASE "daromadar_restore_20261204t000000z" OWNER daromadar_owner;
REVOKE ALL ON DATABASE "daromadar_restore_20261204t000000z" FROM PUBLIC;
GRANT CONNECT ON DATABASE "daromadar_restore_20261204t000000z" TO daromadar_app;
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
ALTER ROLE daromadar_app IN DATABASE "daromadar_restore_20261204t000000z" SET search_path = '';
ALTER ROLE daromadar_app IN DATABASE "daromadar_restore_20261204t000000z" SET statement_timeout = '30s';
ALTER ROLE daromadar_app IN DATABASE "daromadar_restore_20261204t000000z" SET idle_in_transaction_session_timeout = '60s';
