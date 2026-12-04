CREATE ROLE daromadar_owner LOGIN PASSWORD '<generated>';
CREATE ROLE daromadar_app   LOGIN PASSWORD '<generated>';
CREATE DATABASE daromadar OWNER daromadar_owner;
-- connected to database daromadar:
REVOKE ALL ON DATABASE daromadar FROM PUBLIC;
GRANT CONNECT ON DATABASE daromadar TO daromadar_app;
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
ALTER ROLE daromadar_app IN DATABASE daromadar SET search_path = '';
ALTER ROLE daromadar_app IN DATABASE daromadar SET statement_timeout = '30s';
ALTER ROLE daromadar_app IN DATABASE daromadar SET idle_in_transaction_session_timeout = '60s';
