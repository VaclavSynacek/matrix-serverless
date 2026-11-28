terraform {
  required_providers {
    aws = { source = "hashicorp/aws" }
  }
}

variable "bucket_name" { type = string }
variable "archive" { type = string }
variable "disposable" {
  type    = bool
  default = false
}

data "aws_caller_identity" "current" {}

resource "aws_s3_bucket" "runtime" {
  bucket        = var.bucket_name
  force_destroy = var.disposable
}

resource "aws_s3_bucket_public_access_block" "runtime" {
  bucket                  = aws_s3_bucket.runtime.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}

resource "aws_s3_bucket_versioning" "runtime" {
  bucket = aws_s3_bucket.runtime.id
  versioning_configuration { status = "Enabled" }
}

resource "aws_s3_bucket_policy" "runtime" {
  bucket = aws_s3_bucket.runtime.id
  policy = jsonencode({ Version = "2012-10-17", Statement = [{
    Effect    = "Allow", Principal = { Service = "lambda.amazonaws.com" },
    Action    = ["s3:GetObject", "s3:GetObjectVersion"], Resource = "${aws_s3_bucket.runtime.arn}/native/*",
    Condition = { StringEquals = { "aws:SourceAccount" = data.aws_caller_identity.current.account_id } }
  }] })
}

variable "rollback_archive" {
  description = "Optional tested previous native ZIP, stored separately from the current release."
  type        = string
  default     = null
}

resource "aws_s3_object" "rollback" {
  count       = var.rollback_archive == null ? 0 : 1
  bucket      = aws_s3_bucket.runtime.id
  key         = "native/rollback/${filesha256(var.rollback_archive)}.zip"
  source      = var.rollback_archive
  source_hash = filesha256(var.rollback_archive)
  depends_on  = [aws_s3_bucket_versioning.runtime]
}

output "rollback" {
  value = one([for object in aws_s3_object.rollback : {
    bucket = object.bucket, key = object.key, version_id = object.version_id
  }])
  depends_on = [aws_s3_bucket_policy.runtime, aws_s3_bucket_public_access_block.runtime]
}

resource "aws_s3_object" "release" {
  bucket      = aws_s3_bucket.runtime.id
  key         = "native/${filesha256(var.archive)}.zip"
  source      = var.archive
  source_hash = filesha256(var.archive)
  depends_on  = [aws_s3_bucket_versioning.runtime]
}

output "release" {
  value = {
    bucket     = aws_s3_bucket.runtime.id
    key        = aws_s3_object.release.key
    version_id = aws_s3_object.release.version_id
  }
  depends_on = [aws_s3_bucket_policy.runtime, aws_s3_bucket_public_access_block.runtime]
}
