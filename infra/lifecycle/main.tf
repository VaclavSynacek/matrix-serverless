terraform {
  required_providers {
    aws = { source = "hashicorp/aws", version = "6.74.0" }
  }
}
provider "aws" { region = "eu-central-1" }
data "aws_caller_identity" "current" {}
variable "probe_tag" { default = "one" }
resource "aws_s3_bucket" "probe" {
  bucket        = "matrix-g0-lifecycle-${data.aws_caller_identity.current.account_id}"
  force_destroy = false
  tags          = { G0Lifecycle = var.probe_tag }
}
resource "aws_s3_bucket_public_access_block" "probe" {
  bucket                  = aws_s3_bucket.probe.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}
