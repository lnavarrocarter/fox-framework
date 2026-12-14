CREATE TABLE fox_sql_users (
    id BIGSERIAL PRIMARY KEY,
    email TEXT NOT NULL,
    CONSTRAINT fox_sql_users_email_key UNIQUE (email)
);
