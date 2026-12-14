CREATE TABLE fox_sql_users (
    id BIGINT AUTO_INCREMENT PRIMARY KEY,
    email VARCHAR(255) NOT NULL,
    CONSTRAINT fox_sql_users_email_key UNIQUE (email)
);
